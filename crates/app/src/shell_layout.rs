//! Resizable 3-column shell layout state and persistence (spec §4.5).
//!
//! Column widths, draggable resize state, collapsible sidebar sections, and
//! `state.db` persistence under `"desktop_shell_layout_v1"`.

use agent_desk_core::settings_store::SettingsStore;
use serde::{Deserialize, Serialize};

/// Default width of the Sidebar (Cột 1).
pub const SIDEBAR_DEFAULT_WIDTH: f32 = 272.0;
/// Minimum width the Sidebar can be dragged to.
pub const SIDEBAR_MIN_WIDTH: f32 = 200.0;
/// Maximum width the Sidebar can be dragged to.
pub const SIDEBAR_MAX_WIDTH: f32 = 460.0;
/// Default width of the Inbox (Cột 2).
pub const INBOX_DEFAULT_WIDTH: f32 = 348.0;
/// Minimum width the Inbox can be dragged to.
pub const INBOX_MIN_WIDTH: f32 = 240.0;
/// Maximum width the Inbox can be dragged to.
pub const INBOX_MAX_WIDTH: f32 = 560.0;
/// Width of each 6px resize gutter between columns (2 gutters = 12px).
pub const HANDLE_WIDTH: f32 = 6.0;
/// Minimum width guaranteed for the Chat column (Cột 3) when space allows.
pub const MIN_CHAT_WIDTH: f32 = 360.0;
/// Minimum window width (fits 200 + 240 + 12 + 360 = 812 < 880).
pub const WINDOW_MIN_WIDTH: f32 = 880.0;
/// Minimum window height.
pub const WINDOW_MIN_HEIGHT: f32 = 560.0;
/// Height of the full-width custom top bar.
pub const TITLEBAR_BAND_HEIGHT: f32 = 38.0;
/// Reserved width on the left of the top bar for the always-visible macOS traffic lights.
pub const TRAFFIC_LIGHT_RESERVED_WIDTH: f32 = 84.0;
/// Default right-split percentage for the Git Diff panel next to Chat.
pub const DIFF_SPLIT_DEFAULT_PCT: f32 = 46.0;
/// Minimum right-split percentage for the Git Diff panel.
pub const DIFF_SPLIT_MIN_PCT: f32 = 28.0;
/// Maximum right-split percentage for the Git Diff panel.
pub const DIFF_SPLIT_MAX_PCT: f32 = 72.0;
/// Minimum container width required to show Chat and Git Diff side by side.
pub const DIFF_SPLIT_MIN_CONTAINER_WIDTH: f32 = 760.0;

pub const SHELL_LAYOUT_SETTING_BUCKET: &str = "setting";
pub const SHELL_LAYOUT_SETTING_KEY: &str = "desktop_shell_layout_v1";
const SHELL_LAYOUT_SCHEMA: u32 = 1;

/// Collapsible sections inside the Sidebar, in display order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarSection {
    Projects,
    Status,
    Labels,
}

impl SidebarSection {
    /// Index into `ShellLayout::collapsed_sections`.
    pub fn index(self) -> usize {
        match self {
            Self::Projects => 0,
            Self::Status => 1,
            Self::Labels => 2,
        }
    }
}

/// Persisted shell layout: column widths, sidebar visibility, diff split ratio, and collapsed sidebar sections.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShellLayout {
    pub sidebar_width: f32,
    pub inbox_width: f32,
    pub sidebar_collapsed: bool,
    pub diff_split_pct: f32,
    /// `false` = section expanded. Indexed by `SidebarSection::index`.
    pub collapsed_sections: [bool; 3],
}

impl Default for ShellLayout {
    fn default() -> Self {
        Self {
            sidebar_width: SIDEBAR_DEFAULT_WIDTH,
            inbox_width: INBOX_DEFAULT_WIDTH,
            sidebar_collapsed: false,
            diff_split_pct: DIFF_SPLIT_DEFAULT_PCT,
            collapsed_sections: [false; 3],
        }
    }
}

/// In-progress drag adjusting the horizontal split between Chat and the right Git Diff pane.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DiffSplitDrag {
    pub start_x: f32,
    pub start_pct: f32,
    pub container_width: f32,
}

/// Computes the clamped right Diff split percentage while dragging the center handle.
/// Dragging the handle left (`current_x < start_x`) widens the right Diff pane.
pub fn compute_diff_split_drag_pct(drag: DiffSplitDrag, current_x: f32) -> f32 {
    if !current_x.is_finite() || !drag.start_x.is_finite() || !drag.container_width.is_finite() {
        return ShellLayout::clamp_diff_split_pct(drag.start_pct);
    }
    let usable = (drag.container_width - HANDLE_WIDTH).max(0.0);
    if usable <= 1.0 {
        return ShellLayout::clamp_diff_split_pct(drag.start_pct);
    }
    let delta_pct = ((drag.start_x - current_x) / usable) * 100.0;
    ShellLayout::clamp_diff_split_pct(drag.start_pct + delta_pct)
}

/// Which tab is active inside the chat right split pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RightPaneTab {
    #[default]
    Diff,
    Files,
}

/// Which of the 3 desktop columns currently holds keyboard focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusedColumn {
    Sidebar,
    Inbox,
    Chat,
}

/// Which column a resize drag is adjusting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeColumn {
    Sidebar,
    Inbox,
}

/// In-progress column resize drag captured at mouse-down.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColumnResizeDrag {
    pub column: ResizeColumn,
    pub start_x: f32,
    pub start_width: f32,
}

impl ShellLayout {
    /// Clamps a sidebar width into `[SIDEBAR_MIN_WIDTH, SIDEBAR_MAX_WIDTH]`;
    /// NaN falls back to the default width.
    pub fn clamp_sidebar_width(width: f32) -> f32 {
        if width.is_nan() {
            return SIDEBAR_DEFAULT_WIDTH;
        }
        width.clamp(SIDEBAR_MIN_WIDTH, SIDEBAR_MAX_WIDTH)
    }

    /// Clamps an inbox width into `[INBOX_MIN_WIDTH, INBOX_MAX_WIDTH]`;
    /// NaN falls back to the default width.
    pub fn clamp_inbox_width(width: f32) -> f32 {
        if width.is_nan() {
            return INBOX_DEFAULT_WIDTH;
        }
        width.clamp(INBOX_MIN_WIDTH, INBOX_MAX_WIDTH)
    }

    /// Clamps the right-side Git Diff split percentage into `[DIFF_SPLIT_MIN_PCT, DIFF_SPLIT_MAX_PCT]`;
    /// non-finite values fall back to `DIFF_SPLIT_DEFAULT_PCT`.
    pub fn clamp_diff_split_pct(pct: f32) -> f32 {
        if !pct.is_finite() {
            return DIFF_SPLIT_DEFAULT_PCT;
        }
        pct.clamp(DIFF_SPLIT_MIN_PCT, DIFF_SPLIT_MAX_PCT)
    }

    /// Returns `(chat_left_w, diff_right_w)` when `container_w` is wide enough
    /// to show Chat and Git Diff side by side, or `None` on narrow panes.
    pub fn diff_split_widths(container_w: f32, diff_pct: f32) -> Option<(f32, f32)> {
        if !container_w.is_finite() || container_w < DIFF_SPLIT_MIN_CONTAINER_WIDTH {
            return None;
        }
        let usable = (container_w - HANDLE_WIDTH).max(0.0);
        let pct = Self::clamp_diff_split_pct(diff_pct);
        let diff_w = usable * (pct / 100.0);
        let chat_w = (usable - diff_w).max(0.0);
        Some((chat_w, diff_w))
    }

    /// Effective `(sidebar_w, inbox_w, chat_w)` for an expanded Sidebar.
    /// Preferred widths are clamped first; if the chat column would drop
    /// below `MIN_CHAT_WIDTH`, the Inbox shrinks toward `INBOX_MIN_WIDTH`
    /// before the Sidebar shrinks toward `SIDEBAR_MIN_WIDTH`.
    pub fn effective_widths(&self, window_w: f32) -> (f32, f32, f32) {
        let w = sanitize_window_width(window_w);
        let mut sidebar_w = Self::clamp_sidebar_width(self.sidebar_width);
        let mut inbox_w = Self::clamp_inbox_width(self.inbox_width);
        let handles = 2.0 * HANDLE_WIDTH;

        let mut chat_w = (w - sidebar_w - inbox_w - handles).max(0.0);
        if chat_w < MIN_CHAT_WIDTH {
            // Shrink the Inbox first.
            let reducible = (inbox_w - INBOX_MIN_WIDTH).max(0.0);
            let take = (MIN_CHAT_WIDTH - chat_w).min(reducible);
            inbox_w -= take;
            chat_w = (w - sidebar_w - inbox_w - handles).max(0.0);
        }
        if chat_w < MIN_CHAT_WIDTH {
            // Then shrink the Sidebar.
            let reducible = (sidebar_w - SIDEBAR_MIN_WIDTH).max(0.0);
            let take = (MIN_CHAT_WIDTH - chat_w).min(reducible);
            sidebar_w -= take;
            chat_w = (w - sidebar_w - inbox_w - handles).max(0.0);
        }
        (sidebar_w, inbox_w, chat_w)
    }

    /// Effective widths when the whole Sidebar is collapsed: no Sidebar
    /// column, one 6px gutter between Inbox and Chat. Shrinks the Inbox
    /// toward `INBOX_MIN_WIDTH` if needed to protect `MIN_CHAT_WIDTH`.
    pub fn effective_widths_collapsed(&self, window_w: f32) -> (f32, f32, f32) {
        let w = sanitize_window_width(window_w);
        let mut inbox_w = Self::clamp_inbox_width(self.inbox_width);
        let mut chat_w = (w - inbox_w - HANDLE_WIDTH).max(0.0);
        if chat_w < MIN_CHAT_WIDTH {
            let reducible = (inbox_w - INBOX_MIN_WIDTH).max(0.0);
            let take = (MIN_CHAT_WIDTH - chat_w).min(reducible);
            inbox_w -= take;
            chat_w = (w - inbox_w - HANDLE_WIDTH).max(0.0);
        }
        (0.0, inbox_w, chat_w)
    }

    /// Returns a new layout with the dragged column's width updated by the
    /// mouse delta from drag start, clamped to its min/max bounds. A NaN
    /// `current_x` keeps the drag's starting width.
    pub fn apply_resize_drag(&self, drag: &ColumnResizeDrag, current_x: f32) -> ShellLayout {
        let delta = if current_x.is_finite() && drag.start_x.is_finite() {
            current_x - drag.start_x
        } else {
            0.0
        };
        let mut next = *self;
        let width = drag.start_width + delta;
        match drag.column {
            ResizeColumn::Sidebar => next.sidebar_width = Self::clamp_sidebar_width(width),
            ResizeColumn::Inbox => next.inbox_width = Self::clamp_inbox_width(width),
        }
        next
    }

    /// Resets a column's width to its default (double-click on the handle).
    pub fn reset_width(&mut self, column: ResizeColumn) {
        match column {
            ResizeColumn::Sidebar => self.sidebar_width = SIDEBAR_DEFAULT_WIDTH,
            ResizeColumn::Inbox => self.inbox_width = INBOX_DEFAULT_WIDTH,
        }
    }

    pub fn is_section_collapsed(&self, section: SidebarSection) -> bool {
        self.collapsed_sections[section.index()]
    }

    pub fn toggle_section(&mut self, section: SidebarSection) {
        let idx = section.index();
        self.collapsed_sections[idx] = !self.collapsed_sections[idx];
    }
}

fn sanitize_window_width(window_w: f32) -> f32 {
    if window_w.is_finite() {
        window_w.max(0.0)
    } else {
        0.0
    }
}

/// Chat column width shared by Cột 3 and split-pane span math; picks the
/// collapsed or expanded variant based on `sidebar_collapsed`.
pub fn column3_width(layout: &ShellLayout, window_w: f32, sidebar_collapsed: bool) -> f32 {
    if sidebar_collapsed {
        layout.effective_widths_collapsed(window_w).2
    } else {
        layout.effective_widths(window_w).2
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
struct CollapsedSectionsJson {
    #[serde(default)]
    projects: bool,
    #[serde(default)]
    status: bool,
    #[serde(default)]
    labels: bool,
}

/// `collapsed_sections` accepts the canonical object form plus a 3-element
/// boolean array; anything else (or a wrong-length array) sanitizes to the
/// all-expanded default.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum CollapsedSectionsIn {
    // `List` must come first: serde can also deserialize a struct from a
    // sequence positionally, which would silently accept wrong-length arrays.
    List(Vec<bool>),
    Object(CollapsedSectionsJson),
}

impl From<CollapsedSectionsJson> for [bool; 3] {
    fn from(v: CollapsedSectionsJson) -> Self {
        [v.projects, v.status, v.labels]
    }
}

#[derive(Debug, Serialize)]
struct ShellLayoutPayload {
    schema: u32,
    sidebar_width: f32,
    inbox_width: f32,
    sidebar_collapsed: bool,
    diff_split_pct: f32,
    collapsed_sections: CollapsedSectionsJson,
}

#[derive(Debug, Deserialize)]
struct ShellLayoutPayloadIn {
    schema: u32,
    #[serde(default = "default_sidebar_width_json")]
    sidebar_width: f32,
    #[serde(default = "default_inbox_width_json")]
    inbox_width: f32,
    #[serde(default)]
    sidebar_collapsed: bool,
    #[serde(default = "default_diff_split_pct_json")]
    diff_split_pct: f32,
    #[serde(default)]
    collapsed_sections: Option<CollapsedSectionsIn>,
}

fn default_sidebar_width_json() -> f32 {
    SIDEBAR_DEFAULT_WIDTH
}

fn default_inbox_width_json() -> f32 {
    INBOX_DEFAULT_WIDTH
}

fn default_diff_split_pct_json() -> f32 {
    DIFF_SPLIT_DEFAULT_PCT
}

fn sanitize_width(width: f32, clamp: fn(f32) -> f32, default: f32) -> f32 {
    if width.is_finite() {
        clamp(width)
    } else {
        default
    }
}

fn collapsed_from_input(input: Option<CollapsedSectionsIn>) -> [bool; 3] {
    match input {
        Some(CollapsedSectionsIn::Object(obj)) => obj.into(),
        Some(CollapsedSectionsIn::List(list)) if list.len() == 3 => [list[0], list[1], list[2]],
        _ => [false; 3],
    }
}

/// Loads the persisted shell layout; missing/corrupt/unsupported data falls
/// back to [`ShellLayout::default`] with a stderr warning. Widths are clamped
/// to their bounds and non-finite values reset to defaults.
pub fn load_shell_layout(store: Option<&SettingsStore>) -> ShellLayout {
    let Some(store) = store else {
        return ShellLayout::default();
    };
    let raw = match store.get_kv(SHELL_LAYOUT_SETTING_BUCKET, SHELL_LAYOUT_SETTING_KEY) {
        Ok(Some(raw)) => raw,
        Ok(None) => return ShellLayout::default(),
        Err(err) => {
            eprintln!("agent-desk: failed to read {SHELL_LAYOUT_SETTING_KEY}: {err}");
            return ShellLayout::default();
        }
    };
    let payload: ShellLayoutPayloadIn = match serde_json::from_str(&raw) {
        Ok(payload) => payload,
        Err(err) => {
            eprintln!("agent-desk: corrupt {SHELL_LAYOUT_SETTING_KEY}: {err}");
            return ShellLayout::default();
        }
    };
    if payload.schema != SHELL_LAYOUT_SCHEMA {
        eprintln!(
            "agent-desk: unsupported {SHELL_LAYOUT_SETTING_KEY} schema {}",
            payload.schema
        );
        return ShellLayout::default();
    }
    ShellLayout {
        sidebar_width: sanitize_width(
            payload.sidebar_width,
            ShellLayout::clamp_sidebar_width,
            SIDEBAR_DEFAULT_WIDTH,
        ),
        inbox_width: sanitize_width(
            payload.inbox_width,
            ShellLayout::clamp_inbox_width,
            INBOX_DEFAULT_WIDTH,
        ),
        sidebar_collapsed: payload.sidebar_collapsed,
        diff_split_pct: ShellLayout::clamp_diff_split_pct(payload.diff_split_pct),
        collapsed_sections: collapsed_from_input(payload.collapsed_sections),
    }
}

/// Persists the shell layout. `None` store is a no-op; write errors are
/// returned but never crash the app.
pub fn save_shell_layout(
    store: Option<&SettingsStore>,
    layout: &ShellLayout,
) -> Result<(), String> {
    let Some(store) = store else {
        return Ok(());
    };
    let [projects, status, labels] = layout.collapsed_sections;
    let payload = ShellLayoutPayload {
        schema: SHELL_LAYOUT_SCHEMA,
        sidebar_width: ShellLayout::clamp_sidebar_width(layout.sidebar_width),
        inbox_width: ShellLayout::clamp_inbox_width(layout.inbox_width),
        sidebar_collapsed: layout.sidebar_collapsed,
        diff_split_pct: ShellLayout::clamp_diff_split_pct(layout.diff_split_pct),
        collapsed_sections: CollapsedSectionsJson {
            projects,
            status,
            labels,
        },
    };
    let raw = serde_json::to_string(&payload)
        .map_err(|err| format!("failed to serialize {SHELL_LAYOUT_SETTING_KEY}: {err}"))?;
    store
        .set_kv(SHELL_LAYOUT_SETTING_BUCKET, SHELL_LAYOUT_SETTING_KEY, &raw)
        .map_err(|err| format!("failed to save {SHELL_LAYOUT_SETTING_KEY}: {err}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(label: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let dir = std::env::temp_dir().join(format!(
                "agent-desk-shell-layout-{label}-{}-{nanos}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).expect("create temp dir");
            Self(dir)
        }
        fn path(&self) -> &std::path::Path {
            &self.0
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn defaults_match_design() {
        let layout = ShellLayout::default();
        assert_eq!(layout.sidebar_width, SIDEBAR_DEFAULT_WIDTH);
        assert_eq!(layout.inbox_width, INBOX_DEFAULT_WIDTH);
        assert_eq!(layout.collapsed_sections, [false; 3]);

        let (sidebar_w, inbox_w, chat_w) = layout.effective_widths(1280.0);
        // 1280 - 272 - 348 - 12 (two 6px handles) = 648
        assert_eq!((sidebar_w, inbox_w, chat_w), (272.0, 348.0, 648.0));
    }

    #[test]
    fn clamp_enforces_min_max_and_rejects_nan() {
        assert_eq!(ShellLayout::clamp_sidebar_width(100.0), SIDEBAR_MIN_WIDTH);
        assert_eq!(ShellLayout::clamp_sidebar_width(9999.0), SIDEBAR_MAX_WIDTH);
        assert_eq!(
            ShellLayout::clamp_sidebar_width(f32::NAN),
            SIDEBAR_DEFAULT_WIDTH
        );
        assert_eq!(
            ShellLayout::clamp_sidebar_width(f32::INFINITY),
            SIDEBAR_MAX_WIDTH
        );
        assert_eq!(
            ShellLayout::clamp_sidebar_width(f32::NEG_INFINITY),
            SIDEBAR_MIN_WIDTH
        );

        assert_eq!(ShellLayout::clamp_inbox_width(100.0), INBOX_MIN_WIDTH);
        assert_eq!(ShellLayout::clamp_inbox_width(9999.0), INBOX_MAX_WIDTH);
        assert_eq!(
            ShellLayout::clamp_inbox_width(f32::NAN),
            INBOX_DEFAULT_WIDTH
        );
    }

    #[test]
    fn effective_widths_shrinks_inbox_then_sidebar_to_keep_chat_min() {
        let layout = ShellLayout::default();

        // 950: chat would be 318 < 360; Inbox absorbs the whole deficit,
        // Sidebar stays at its preferred width.
        let (sb, ib, chat) = layout.effective_widths(950.0);
        assert_eq!(sb, SIDEBAR_DEFAULT_WIDTH);
        assert_eq!(ib, 306.0);
        assert_eq!(chat, MIN_CHAT_WIDTH);

        // 850: Inbox hits its min first, then Sidebar shrinks.
        let (sb, ib, chat) = layout.effective_widths(850.0);
        assert_eq!(ib, INBOX_MIN_WIDTH);
        assert_eq!(sb, 238.0);
        assert_eq!(chat, MIN_CHAT_WIDTH);

        // Window smaller than mins + handles: floors at minimums, chat = 0.
        let (sb, ib, chat) = layout.effective_widths(100.0);
        assert_eq!(sb, SIDEBAR_MIN_WIDTH);
        assert_eq!(ib, INBOX_MIN_WIDTH);
        assert_eq!(chat, 0.0);

        // NaN window width degrades to zero chat without panicking.
        let (_, _, chat) = layout.effective_widths(f32::NAN);
        assert_eq!(chat, 0.0);

        // Collapsed Sidebar: no sidebar column, single 6px gutter.
        let (sb, ib, chat) = layout.effective_widths_collapsed(1000.0);
        assert_eq!((sb, ib, chat), (0.0, 348.0, 646.0));
        assert_eq!(column3_width(&layout, 1000.0, true), 646.0);
        // 1000 - 272 - 348 - 12 = 368 (>= MIN_CHAT_WIDTH, no shrink).
        assert_eq!(column3_width(&layout, 1000.0, false), 368.0);

        // Collapsed Sidebar still protects MIN_CHAT_WIDTH by shrinking Inbox.
        let wide_inbox = ShellLayout {
            inbox_width: INBOX_MAX_WIDTH,
            ..Default::default()
        };
        let (sb, ib, chat) = wide_inbox.effective_widths_collapsed(880.0);
        assert_eq!(sb, 0.0);
        assert!(
            chat >= MIN_CHAT_WIDTH,
            "expected chat >= {MIN_CHAT_WIDTH}, got {chat}"
        );
        assert_eq!(ib + HANDLE_WIDTH + chat, 880.0);
        assert!(ib >= INBOX_MIN_WIDTH);
    }

    #[test]
    fn resize_drag_delta_and_clamp_for_both_columns() {
        let layout = ShellLayout::default();

        let drag = ColumnResizeDrag {
            column: ResizeColumn::Sidebar,
            start_x: 300.0,
            start_width: 272.0,
        };
        let next = layout.apply_resize_drag(&drag, 350.0);
        assert_eq!(next.sidebar_width, 322.0);
        assert_eq!(next.inbox_width, INBOX_DEFAULT_WIDTH);
        // Drag far right clamps at max; original layout is untouched.
        let next = layout.apply_resize_drag(&drag, 9999.0);
        assert_eq!(next.sidebar_width, SIDEBAR_MAX_WIDTH);
        assert_eq!(layout.sidebar_width, SIDEBAR_DEFAULT_WIDTH);
        // NaN pointer keeps the starting width.
        let next = layout.apply_resize_drag(&drag, f32::NAN);
        assert_eq!(next.sidebar_width, 272.0);

        // Inbox handle sits on the right edge of Cột 2: dragging left
        // shrinks it, dragging right grows it, clamped at both ends.
        let inbox_drag = ColumnResizeDrag {
            column: ResizeColumn::Inbox,
            start_x: 900.0,
            start_width: 348.0,
        };
        let next = layout.apply_resize_drag(&inbox_drag, 800.0);
        assert_eq!(next.inbox_width, 248.0);
        let next = layout.apply_resize_drag(&inbox_drag, 0.0);
        assert_eq!(next.inbox_width, INBOX_MIN_WIDTH);
        let next = layout.apply_resize_drag(&inbox_drag, 9999.0);
        assert_eq!(next.inbox_width, INBOX_MAX_WIDTH);
    }

    #[test]
    fn double_click_resets_width_to_default() {
        let mut layout = ShellLayout {
            sidebar_width: 400.0,
            inbox_width: 500.0,
            sidebar_collapsed: false,
            diff_split_pct: DIFF_SPLIT_DEFAULT_PCT,
            collapsed_sections: [true, true, true],
        };
        layout.reset_width(ResizeColumn::Sidebar);
        assert_eq!(layout.sidebar_width, SIDEBAR_DEFAULT_WIDTH);
        assert_eq!(layout.inbox_width, 500.0);
        layout.reset_width(ResizeColumn::Inbox);
        assert_eq!(layout.inbox_width, INBOX_DEFAULT_WIDTH);
        // Reset does not touch collapsed sections.
        assert_eq!(layout.collapsed_sections, [true; 3]);
    }

    #[test]
    fn shell_layout_load_save_roundtrip_and_sanitizes_invalid_json() {
        let dir = TempDir::new("roundtrip");
        let store = SettingsStore::open(dir.path().join("state.db")).expect("open store");

        // Missing key -> default.
        assert_eq!(load_shell_layout(Some(&store)), ShellLayout::default());

        // Roundtrip a non-default layout.
        let layout = ShellLayout {
            sidebar_width: 300.0,
            inbox_width: 400.0,
            sidebar_collapsed: false,
            diff_split_pct: DIFF_SPLIT_DEFAULT_PCT,
            collapsed_sections: [true, false, true],
        };
        save_shell_layout(Some(&store), &layout).expect("save layout");
        assert_eq!(load_shell_layout(Some(&store)), layout);

        // Out-of-range widths are clamped on load.
        store
            .set_kv(
                SHELL_LAYOUT_SETTING_BUCKET,
                SHELL_LAYOUT_SETTING_KEY,
                r#"{"schema":1,"sidebar_width":9999.0,"inbox_width":10.0}"#,
            )
            .expect("write wide");
        let loaded = load_shell_layout(Some(&store));
        assert_eq!(loaded.sidebar_width, SIDEBAR_MAX_WIDTH);
        assert_eq!(loaded.inbox_width, INBOX_MIN_WIDTH);
        assert_eq!(loaded.collapsed_sections, [false; 3]);

        // Missing fields fall back to defaults individually.
        store
            .set_kv(
                SHELL_LAYOUT_SETTING_BUCKET,
                SHELL_LAYOUT_SETTING_KEY,
                r#"{"schema":1,"sidebar_width":320.0}"#,
            )
            .expect("write partial");
        let loaded = load_shell_layout(Some(&store));
        assert_eq!(loaded.sidebar_width, 320.0);
        assert_eq!(loaded.inbox_width, INBOX_DEFAULT_WIDTH);
        assert_eq!(loaded.collapsed_sections, [false; 3]);

        // Wrong-length collapsed array sanitizes to all-expanded while
        // keeping the valid widths.
        store
            .set_kv(
                SHELL_LAYOUT_SETTING_BUCKET,
                SHELL_LAYOUT_SETTING_KEY,
                r#"{"schema":1,"sidebar_width":300.0,"inbox_width":300.0,"collapsed_sections":[true,false]}"#,
            )
            .expect("write bad array");
        let loaded = load_shell_layout(Some(&store));
        assert_eq!(loaded.sidebar_width, 300.0);
        assert_eq!(loaded.inbox_width, 300.0);
        assert_eq!(loaded.collapsed_sections, [false; 3]);

        // A well-formed 3-element array is also accepted.
        store
            .set_kv(
                SHELL_LAYOUT_SETTING_BUCKET,
                SHELL_LAYOUT_SETTING_KEY,
                r#"{"schema":1,"collapsed_sections":[true,true,false]}"#,
            )
            .expect("write array");
        assert_eq!(
            load_shell_layout(Some(&store)).collapsed_sections,
            [true, true, false]
        );

        // Unsupported schema -> default.
        store
            .set_kv(
                SHELL_LAYOUT_SETTING_BUCKET,
                SHELL_LAYOUT_SETTING_KEY,
                r#"{"schema":2,"sidebar_width":300.0,"inbox_width":300.0}"#,
            )
            .expect("write schema2");
        assert_eq!(load_shell_layout(Some(&store)), ShellLayout::default());

        // Corrupt JSON -> default, no panic.
        store
            .set_kv(
                SHELL_LAYOUT_SETTING_BUCKET,
                SHELL_LAYOUT_SETTING_KEY,
                "{not json",
            )
            .expect("write corrupt");
        assert_eq!(load_shell_layout(Some(&store)), ShellLayout::default());

        // None store -> default on load; save is a no-op success.
        assert_eq!(load_shell_layout(None), ShellLayout::default());
        assert!(save_shell_layout(None, &layout).is_ok());
    }

    #[test]
    fn collapsed_sections_toggle_and_persist() {
        assert_eq!(SidebarSection::Projects.index(), 0);
        assert_eq!(SidebarSection::Status.index(), 1);
        assert_eq!(SidebarSection::Labels.index(), 2);

        let mut layout = ShellLayout::default();
        assert!(!layout.is_section_collapsed(SidebarSection::Projects));
        layout.toggle_section(SidebarSection::Projects);
        assert!(layout.is_section_collapsed(SidebarSection::Projects));
        assert!(!layout.is_section_collapsed(SidebarSection::Status));
        layout.toggle_section(SidebarSection::Labels);
        assert_eq!(layout.collapsed_sections, [true, false, true]);
        // Toggling again restores.
        layout.toggle_section(SidebarSection::Projects);
        assert_eq!(layout.collapsed_sections, [false, false, true]);

        // Collapsed flags survive a save/load roundtrip.
        let dir = TempDir::new("collapsed");
        let store = SettingsStore::open(dir.path().join("state.db")).expect("open store");
        save_shell_layout(Some(&store), &layout).expect("save layout");
        let loaded = load_shell_layout(Some(&store));
        assert_eq!(loaded.collapsed_sections, [false, false, true]);
        assert!(loaded.is_section_collapsed(SidebarSection::Labels));
        assert!(!loaded.is_section_collapsed(SidebarSection::Projects));
    }

    #[test]
    fn sidebar_collapsed_persists_and_defaults_false_for_legacy_json() {
        let dir = TempDir::new("sidebar-collapsed");
        let store = SettingsStore::open(dir.path().join("state.db")).expect("open store");

        // Legacy payload omitting `sidebar_collapsed` defaults to false.
        store
            .set_kv(
                SHELL_LAYOUT_SETTING_BUCKET,
                SHELL_LAYOUT_SETTING_KEY,
                r#"{"schema":1,"sidebar_width":280.0,"inbox_width":360.0}"#,
            )
            .expect("write legacy");
        let legacy = load_shell_layout(Some(&store));
        assert!(!legacy.sidebar_collapsed);

        let collapsed = ShellLayout {
            sidebar_collapsed: true,
            ..legacy
        };
        save_shell_layout(Some(&store), &collapsed).expect("save collapsed");
        let loaded = load_shell_layout(Some(&store));
        assert!(loaded.sidebar_collapsed);
        assert_eq!(loaded.sidebar_width, 280.0);
        assert_eq!(loaded.inbox_width, 360.0);
    }

    #[test]
    fn diff_split_pct_clamps_persists_and_splits_above_breakpoint() {
        assert_eq!(DIFF_SPLIT_DEFAULT_PCT, 46.0);
        assert_eq!(ShellLayout::clamp_diff_split_pct(f32::NAN), 46.0);
        assert_eq!(ShellLayout::clamp_diff_split_pct(10.0), 28.0);
        assert_eq!(ShellLayout::clamp_diff_split_pct(90.0), 72.0);
        assert_eq!(ShellLayout::diff_split_widths(759.0, 46.0), None);
        let (left, right) = ShellLayout::diff_split_widths(1000.0, 46.0).expect("splits");
        assert!((left + right + HANDLE_WIDTH - 1000.0).abs() < 0.01);

        let dir = TempDir::new("diff-split-pct");
        let store = SettingsStore::open(dir.path().join("state.db")).expect("open store");
        store
            .set_kv(
                SHELL_LAYOUT_SETTING_BUCKET,
                SHELL_LAYOUT_SETTING_KEY,
                r#"{"schema":1,"sidebar_width":280.0,"inbox_width":360.0}"#,
            )
            .expect("write legacy");
        assert_eq!(load_shell_layout(Some(&store)).diff_split_pct, 46.0);

        let updated = ShellLayout {
            diff_split_pct: 55.0,
            ..ShellLayout::default()
        };
        save_shell_layout(Some(&store), &updated).expect("save diff pct");
        assert_eq!(load_shell_layout(Some(&store)).diff_split_pct, 55.0);
    }
}
