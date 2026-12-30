//! Design-token-driven GPUI widget primitives (spec §4.4).
//!
//! Every widget takes `&ThemeTokens` (or an `Rgba` already derived from one)
//! so callers never hardcode colors. Element ids are expected to be stable
//! kebab-case strings chosen by the caller. Consumed by the sidebar
//! (Task 9) and the Settings modal (Tasks 7–8); some items are not wired
//! up yet.
//!
//! ## Attribution
//!
//! Widget geometry is ported from `../agent-manager/web/src/styles.css`;
//! icon geometry comes from `crate::icons` (Lucide, ISC license).

use std::sync::Arc;

use agent_desk_core::models::{SessionStatus, SubagentInfo};
use gpui::{
    AnimationExt, AnyElement, Context, CursorStyle, Div, ElementId, FontFeatures, FontWeight,
    Pixels, Point, Rgba, SharedString, Size, Stateful, Styled, Transformation, Window, div,
    prelude::*, px, radians,
};

use crate::icons::{IconName, icon};
use crate::theme::{self, ThemeTokens};

/// Minimum distance (px) a popover menu keeps from every viewport edge.
const MENU_EDGE_MARGIN_PX: f32 = 8.0;

fn transparent() -> Rgba {
    Rgba {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.0,
    }
}

/// `color` with its alpha replaced (keeps RGB channels).
fn tinted(color: Rgba, alpha: f32) -> Rgba {
    Rgba { a: alpha, ..color }
}

/// Stable group name derived from an element id, used for `group_hover`
/// restyles of children (icon/label color changes on row hover).
fn ui_group(id: &ElementId) -> SharedString {
    SharedString::from(format!("ui-kit-{id}"))
}

/// Enables OpenType `tnum` (tabular numbers) on a text element.
fn tabular_nums<T: Styled>(mut el: T) -> T {
    el.text_style()
        .get_or_insert_with(Default::default)
        .font_features = Some(FontFeatures(Arc::new(vec![("tnum".to_string(), 1)])));
    el
}

/// Background of a sidebar row.
///
/// Active rows are covered by `text_primary` at 10%, hovered (non-active)
/// rows at 5%, idle rows are fully transparent so the column background
/// (`bg_deep` / `bg_session_list`) shows through.
pub fn sidebar_row_bg(active: bool, hovered: bool, p: &ThemeTokens) -> Rgba {
    if active {
        tinted(p.text_primary, 0.10)
    } else if hovered {
        tinted(p.text_primary, 0.05)
    } else {
        transparent()
    }
}

/// Opaque background for a popover menu: `menu_bg` composited over `bg_deep`
/// (light themes store `menu_bg` with alpha ~0.94–0.96).
pub fn popover_menu_bg(p: &ThemeTokens) -> Rgba {
    theme::opaque_over(p.menu_bg, p.bg_deep)
}

/// Clamps a desired top-left menu position so the menu stays inside the
/// viewport with at least [`MENU_EDGE_MARGIN_PX`] px from every edge.
///
/// `anchor` is the desired top-left corner (typically the click point).
/// Horizontally the menu is shifted left/right to fit. Vertically the menu
/// prefers to open below the anchor; if it would overflow the bottom edge it
/// flips above the anchor, and if there is not enough room above either, the
/// position is clamped to the largest fitting spot.
pub fn clamp_menu_position(
    anchor: Point<Pixels>,
    window: Size<Pixels>,
    menu: Size<Pixels>,
) -> (Pixels, Pixels) {
    let margin = MENU_EDGE_MARGIN_PX;
    let win_w = f32::from(window.width);
    let win_h = f32::from(window.height);
    let menu_w = f32::from(menu.width);
    let menu_h = f32::from(menu.height);

    let mut x = f32::from(anchor.x);
    if menu_w + margin * 2.0 <= win_w {
        x = x.clamp(margin, win_w - margin - menu_w);
    } else {
        // Menu wider than the usable viewport: pin to the left margin.
        x = margin;
    }

    let mut y = f32::from(anchor.y);
    if y + menu_h > win_h - margin {
        let flipped = y - menu_h;
        if flipped >= margin {
            y = flipped;
        } else {
            y = (win_h - margin - menu_h).max(margin);
        }
    } else {
        y = y.max(margin);
    }

    (px(x), px(y))
}

/// Non-interactive status dot (footer 7px, badge 6px, label dot 8px).
pub fn status_dot(color: Rgba, size: Pixels) -> Div {
    div()
        .w(size)
        .h(size)
        .rounded_full()
        .flex_shrink_0()
        .bg(color)
}

/// Visual color tone for the rotating session/subagent status spinner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusSpinnerTone {
    Running,
    Subagent,
    Warn,
}

/// Resolved indicator rendered for a session or subagent status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionStatusIndicator {
    Spinner(StatusSpinnerTone),
    ErrorBadge,
    Hidden,
}

/// Maps a session status (plus `waiting_subagents`) to its UI indicator.
/// Matches the Go reference: `WaitingPermission` wins over `waiting_subagents`,
/// `Error` keeps the red badge, and `Idle` is hidden.
pub fn resolve_session_status_indicator(
    status: SessionStatus,
    waiting_subagents: bool,
) -> SessionStatusIndicator {
    match status {
        SessionStatus::WaitingPermission => {
            SessionStatusIndicator::Spinner(StatusSpinnerTone::Warn)
        }
        SessionStatus::Running if waiting_subagents => {
            SessionStatusIndicator::Spinner(StatusSpinnerTone::Subagent)
        }
        SessionStatus::Running => SessionStatusIndicator::Spinner(StatusSpinnerTone::Running),
        SessionStatus::Error => SessionStatusIndicator::ErrorBadge,
        SessionStatus::Idle => SessionStatusIndicator::Hidden,
    }
}

/// Maps a subagent's info and live permission flag to its UI indicator.
/// Live or persisted pending permissions always elevate to `Warn`.
pub fn resolve_subagent_status_indicator(
    sub: &SubagentInfo,
    has_live_perm: bool,
) -> SessionStatusIndicator {
    if has_live_perm || sub.has_pending_permission {
        return SessionStatusIndicator::Spinner(StatusSpinnerTone::Warn);
    }
    resolve_session_status_indicator(sub.status, false)
}

/// Theme token color for each [`StatusSpinnerTone`].
pub fn status_spinner_color(tone: StatusSpinnerTone, p: &ThemeTokens) -> Rgba {
    match tone {
        StatusSpinnerTone::Running => p.status_positive,
        StatusSpinnerTone::Subagent => p.accent_primary,
        StatusSpinnerTone::Warn => p.accent_amber,
    }
}

/// Rotating circular status spinner SVG animated on the GPU while the window is active.
pub fn status_spinner(
    id: impl Into<ElementId>,
    tone: StatusSpinnerTone,
    size: Pixels,
    p: &ThemeTokens,
) -> AnyElement {
    let color = status_spinner_color(tone, p);
    let svg = icon(IconName::StatusSpinner, color, size).flex_shrink_0();
    if crate::motion::should_animate_repeating() {
        svg.with_animation(
            id,
            crate::motion::spinner_rotation_animation(),
            |el, delta| {
                el.with_transformation(Transformation::rotate(radians(
                    crate::motion::spinner_rotation_radians(delta),
                )))
            },
        )
        .into_any_element()
    } else {
        svg.into_any_element()
    }
}

/// Renders a resolved [`SessionStatusIndicator`], returning `None` for `Hidden`.
pub fn session_status_indicator(
    id: impl Into<ElementId>,
    indicator: SessionStatusIndicator,
    spinner_size: Pixels,
    compact_error: bool,
    p: &ThemeTokens,
) -> Option<AnyElement> {
    match indicator {
        SessionStatusIndicator::Spinner(tone) => Some(status_spinner(id, tone, spinner_size, p)),
        SessionStatusIndicator::ErrorBadge => {
            let (pad_x, pad_y, font_size) = if compact_error {
                (px(5.0), px(1.0), px(9.5))
            } else {
                (px(6.0), px(1.5), px(10.5))
            };
            Some(
                div()
                    .flex_shrink_0()
                    .px(pad_x)
                    .py(pad_y)
                    .rounded_full()
                    .border_1()
                    .border_color(p.status_negative_border)
                    .bg(p.status_negative_surface)
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .text_size(font_size)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.status_negative_ink)
                    .child(status_dot(p.status_negative, px(6.0)))
                    .child("Error")
                    .into_any_element(),
            )
        }
        SessionStatusIndicator::Hidden => None,
    }
}

/// Formats a tooltip label with an optional keyboard shortcut suffix,
/// e.g. `"Hide sidebar (⌘B)"`.
pub fn format_tooltip_with_shortcut(label: &str, shortcut: Option<&str>) -> String {
    let trimmed_label = label.trim();
    match shortcut.map(str::trim).filter(|s| !s.is_empty()) {
        Some(sc) => format!("{trimmed_label} ({sc})"),
        None => trimmed_label.to_string(),
    }
}

struct TooltipView {
    text: SharedString,
    bg: Rgba,
    border: Rgba,
    fg: Rgba,
}

impl Render for TooltipView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(px(8.0))
            .py(px(4.5))
            .rounded(px(6.0))
            .bg(self.bg)
            .border_1()
            .border_color(self.border)
            .shadow_md()
            .text_size(px(11.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(self.fg)
            .whitespace_nowrap()
            .child(self.text.clone())
    }
}

/// Attaches a themed single-line tooltip to any stateful element (typically an
/// icon-only action button).
pub fn with_tooltip(
    el: Stateful<Div>,
    label: impl Into<SharedString>,
    p: &ThemeTokens,
) -> Stateful<Div> {
    let text: SharedString = label.into();
    let bg = p.bg_card;
    let border = p.border_strong;
    let fg = p.text_primary;
    el.tooltip(move |_window, cx| {
        let text = text.clone();
        cx.new(move |_| TooltipView {
            text,
            bg,
            border,
            fg,
        })
        .into()
    })
}

/// Square icon button. `size` is the button edge (32 header / 28 footer /
/// 22 small), `icon_size` the glyph edge (16, or 14–15 for small buttons).
/// Transparent at rest with a `text_primary` 7% hover wash; `active` keeps a
/// 10% wash and a `text_primary` glyph.
pub fn icon_button(
    id: impl Into<ElementId>,
    name: IconName,
    size: Pixels,
    icon_size: Pixels,
    active: bool,
    p: &ThemeTokens,
) -> Stateful<Div> {
    let element_id: ElementId = id.into();
    let group = ui_group(&element_id);
    let radius = if f32::from(size) >= 30.0 {
        px(8.0)
    } else {
        px(6.0)
    };
    let idle_bg = if active {
        tinted(p.text_primary, 0.10)
    } else {
        transparent()
    };
    let hover_bg = tinted(p.text_primary, if active { 0.12 } else { 0.07 });
    let icon_idle = if active { p.text_primary } else { p.text_muted };
    let icon_hover = p.text_primary;

    div()
        .id(element_id)
        .group(group.clone())
        .w(size)
        .h(size)
        .rounded(radius)
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .bg(idle_bg)
        .hover(move |style| style.bg(hover_bg))
        .cursor_pointer()
        .child(
            icon(name, icon_idle, icon_size)
                .group_hover(group, move |style| style.text_color(icon_hover)),
        )
}

/// Leading visual of a [`sidebar_row`]: either an SVG icon (16px) or a
/// colored status dot (8px, centered in the same 16px slot). `accent`
/// overrides the icon color (e.g. lifecycle inks) and is ignored for dots.
#[derive(Debug, Clone, Copy)]
pub enum SidebarRowLeading {
    Icon {
        name: IconName,
        accent: Option<Rgba>,
    },
    Dot(Rgba),
}

/// Sidebar navigation row: min-height 32px, `px(10) py(4)`, `rounded(7px)`,
/// 9px gap between leading visual and label. Label is 13px/18px at weight
/// 450 (`text_secondary`), becoming 550/`text_primary` when active. Optional
/// trailing count (11.5px, tabular, `text_muted` → `text_secondary` when
/// active) and arbitrary trailing element (dot, kbd chip, `…` button).
/// Attach click handlers with `.on_click(cx.listener(...))` on the returned
/// element.
pub fn sidebar_row(
    id: impl Into<ElementId>,
    leading: Option<SidebarRowLeading>,
    label: impl Into<SharedString>,
    count: Option<usize>,
    active: bool,
    trailing: Option<AnyElement>,
    p: &ThemeTokens,
) -> Stateful<Div> {
    let element_id: ElementId = id.into();
    let group = ui_group(&element_id);
    let idle_bg = sidebar_row_bg(active, false, p);
    let hover_bg = sidebar_row_bg(active, true, p);
    let label_color = if active {
        p.text_primary
    } else {
        p.text_secondary
    };
    let label_weight = if active {
        FontWeight(550.0)
    } else {
        FontWeight(450.0)
    };
    let count_color = if active {
        p.text_secondary
    } else {
        p.text_muted
    };

    let mut row = div()
        .id(element_id)
        .group(group.clone())
        .w_full()
        .min_h(px(32.0))
        .px(px(10.0))
        .py(px(4.0))
        .rounded(px(7.0))
        .flex()
        .items_center()
        .gap(px(9.0))
        .bg(idle_bg)
        .hover(move |style| style.bg(hover_bg))
        .cursor_pointer();

    if let Some(leading) = leading {
        let slot = div()
            .w(px(16.0))
            .h(px(16.0))
            .flex()
            .items_center()
            .justify_center()
            .flex_shrink_0();
        row = row.child(match leading {
            SidebarRowLeading::Icon { name, accent } => {
                let icon_idle =
                    accent.unwrap_or(if active { p.text_primary } else { p.text_muted });
                let icon_hot = accent.unwrap_or(p.text_primary);
                slot.child(
                    icon(name, icon_idle, px(16.0))
                        .group_hover(group.clone(), move |style| style.text_color(icon_hot)),
                )
            }
            SidebarRowLeading::Dot(color) => slot.child(status_dot(color, px(8.0))),
        });
    }

    row = row.child(
        div()
            .flex_1()
            .min_w(px(0.0))
            .truncate()
            .text_size(px(13.0))
            .line_height(px(18.0))
            .font_weight(label_weight)
            .text_color(label_color)
            .child(label.into()),
    );

    if let Some(count) = count {
        row = row.child(tabular_nums(
            div()
                .flex_shrink_0()
                .text_size(px(11.5))
                .text_color(count_color)
                .child(count.to_string()),
        ));
    }

    if let Some(trailing) = trailing {
        row = row.child(div().flex_shrink_0().child(trailing));
    }

    row
}

/// Collapsible section header (`Projects`, `Status`, `Labels`): ~28px tall,
/// 10px left margin, 14px chevron (`chevron_right` when collapsed,
/// `chevron_down` when open), 11px/500 `text_muted` label, optional muted
/// meta count, and an optional right-aligned action element (text button or
/// [`icon_button`] sized 22px — built and wired by the caller).
pub fn section_header(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    collapsed: bool,
    meta: Option<SharedString>,
    action: Option<AnyElement>,
    p: &ThemeTokens,
) -> Stateful<Div> {
    let element_id: ElementId = id.into();
    let chevron = if collapsed {
        IconName::ChevronRight
    } else {
        IconName::ChevronDown
    };

    let mut leading = div()
        .flex()
        .items_center()
        .gap(px(6.0))
        .min_w(px(0.0))
        .child(icon(chevron, p.text_muted, px(14.0)))
        .child(
            div()
                .text_size(px(11.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.text_muted)
                .child(label.into()),
        );
    if let Some(meta) = meta {
        leading = leading.child(
            div()
                .flex_shrink_0()
                .text_size(px(11.0))
                .text_color(p.text_muted)
                .child(meta),
        );
    }

    div()
        .id(element_id)
        .w_full()
        .h(px(28.0))
        .pl(px(10.0))
        .pr(px(6.0))
        .flex()
        .items_center()
        .justify_between()
        .rounded(px(6.0))
        .hover(move |style| style.bg(sidebar_row_bg(false, true, p)))
        .cursor_pointer()
        .child(leading)
        .when_some(action, |el, action| {
            el.child(div().flex_shrink_0().child(action))
        })
}

/// Keyboard shortcut chip (e.g. `⌘K`): 11px `text_muted` on a `bg_raised`
/// wash with a `border_hairline` outline, `rounded(4px)`, `px(5) py(1)`.
pub fn kbd_chip(label: impl Into<SharedString>, p: &ThemeTokens) -> Div {
    div()
        .flex_shrink_0()
        .px(px(5.0))
        .py(px(1.0))
        .rounded(px(4.0))
        .border_1()
        .border_color(p.border_hairline)
        .bg(p.bg_raised)
        .text_size(px(11.0))
        .text_color(p.text_muted)
        .child(label.into())
}

/// Subtle 2px top accent bar shown inside a column when focused via `⌘1`/`⌘2`/`⌘3`.
pub fn column_focus_bar(p: &ThemeTokens) -> Div {
    div()
        .absolute()
        .top_0()
        .left_0()
        .right_0()
        .h(px(2.0))
        .bg(p.accent_primary)
}

/// Toggle switch for Settings (Keep Awake, Global Auto-Approve): 36×20
/// `rounded_full` track — `status_positive` when on, `bg_hover` when off —
/// with a 16px knob (`btn_primary_ink` on, `text_muted` off) inset 2px,
/// sliding between the left and right edges. Attach `.on_click(...)` to
/// flip the state.
pub fn toggle_switch(id: impl Into<ElementId>, checked: bool, p: &ThemeTokens) -> Stateful<Div> {
    let track = if checked {
        p.status_positive
    } else {
        p.bg_hover
    };
    let knob = if checked {
        p.btn_primary_ink
    } else {
        p.text_muted
    };

    div()
        .id(id)
        .w(px(36.0))
        .h(px(20.0))
        .rounded_full()
        .flex_shrink_0()
        .bg(track)
        .p(px(2.0))
        .flex()
        .items_center()
        .when(checked, |el| el.justify_end())
        .cursor_pointer()
        .child(
            div()
                .w(px(16.0))
                .h(px(16.0))
                .rounded_full()
                .flex_shrink_0()
                .bg(knob),
        )
}

/// Width of the symmetric overlay resize hit target (±5px around the 1px line).
pub const COLUMN_RESIZE_HIT_WIDTH: f32 = 10.0;

/// 1px-wide full-height column divider with a 6px resize hit target. Renders
/// `border_hairline` at rest and `focus_ring` on hover or while `active`
/// (dragging). The 6px outer handle uses `ml(-5px)` and `justify_end()` so its
/// effective flow width is 1px, the full 6px hit box receives `on_mouse_down`
/// without being occluded by the next column, and the 1px line sits flush on
/// the right edge where the next column cannot paint over it.
pub fn column_resize_handle(
    id: impl Into<ElementId>,
    active: bool,
    p: &ThemeTokens,
) -> Stateful<Div> {
    let element_id: ElementId = id.into();
    let group = ui_group(&element_id);
    let line_idle = p.border_hairline;
    let line_hot = p.focus_ring;

    div()
        .id(element_id)
        .group(group.clone())
        .occlude()
        .relative()
        .flex_shrink_0()
        .w(px(6.0))
        .ml(px(-5.0))
        .h_full()
        .flex()
        .justify_end()
        .cursor(CursorStyle::ResizeLeftRight)
        .child(
            div()
                .w(px(1.0))
                .h_full()
                .bg(if active { line_hot } else { line_idle })
                .group_hover(group, move |style| style.bg(line_hot)),
        )
}

/// Overlay resize handle centered over a 1px column boundary so the full
/// [`COLUMN_RESIZE_HIT_WIDTH`] hit target spans both sides equally without
/// being occluded by either adjacent column. Mount after the columns inside a
/// `.relative()` flex-row container.
pub fn column_resize_overlay_handle(
    id: impl Into<ElementId>,
    line_x: f32,
    active: bool,
    p: &ThemeTokens,
) -> Stateful<Div> {
    let element_id: ElementId = id.into();
    let group = ui_group(&element_id);
    let line_idle = p.border_hairline;
    let line_hot = p.focus_ring;
    let left = line_x + 0.5 - COLUMN_RESIZE_HIT_WIDTH / 2.0;

    div()
        .id(element_id)
        .group(group.clone())
        .occlude()
        .absolute()
        .top_0()
        .bottom_0()
        .left(px(left))
        .w(px(COLUMN_RESIZE_HIT_WIDTH))
        .flex()
        .justify_center()
        .cursor(CursorStyle::ResizeLeftRight)
        .child(
            div()
                .w(px(1.0))
                .h_full()
                .bg(if active { line_hot } else { line_idle })
                .group_hover(group, move |style| style.bg(line_hot)),
        )
}

/// Popover menu row: 30px tall, `px(8)`, 8px gap, `rounded(6px)`. Optional
/// 15px leading icon in `text_muted`, 12.5px label in `text_secondary`
/// (truncating), hover wash `menu_hover_bg` + `text_primary` label. `danger`
/// rows keep `status_negative_ink` text; `checked` appends a trailing
/// `check` icon; `selected` marks the current value with `menu_active_bg`.
pub fn menu_item_row(
    id: impl Into<ElementId>,
    icon_name: Option<IconName>,
    label: impl Into<SharedString>,
    danger: bool,
    checked: bool,
    selected: bool,
    p: &ThemeTokens,
) -> Stateful<Div> {
    let element_id: ElementId = id.into();
    let group = ui_group(&element_id);
    let idle_bg = if selected {
        p.menu_active_bg
    } else {
        transparent()
    };
    let hover_bg = p.menu_hover_bg;
    let label_idle = if danger {
        p.status_negative_ink
    } else {
        p.text_secondary
    };
    let label_hover = if danger {
        p.status_negative_ink
    } else {
        p.text_primary
    };

    let mut row = div()
        .id(element_id)
        .group(group.clone())
        .w_full()
        .h(px(30.0))
        .px(px(8.0))
        .flex()
        .items_center()
        .gap(px(8.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(transparent())
        .bg(idle_bg)
        .hover(move |style| style.bg(hover_bg))
        .cursor_pointer();

    if let Some(name) = icon_name {
        row = row.child(icon(name, p.text_muted, px(15.0)).flex_shrink_0());
    }

    row = row.child(
        div()
            .flex_1()
            .min_w(px(0.0))
            .truncate()
            .text_size(px(12.5))
            .text_color(label_idle)
            .group_hover(group, move |style| style.text_color(label_hover))
            .child(label.into()),
    );

    if checked {
        row = row.child(icon(IconName::Check, p.text_muted, px(15.0)).flex_shrink_0());
    }

    row
}

/// Applies a keyboard-focus highlight (hover wash + subtle accent border) to
/// a menu row without causing layout shift.
pub fn with_menu_focus_highlight<E: Styled>(el: E, highlighted: bool, p: &ThemeTokens) -> E {
    if highlighted {
        el.bg(p.menu_hover_bg).border_1().border_color(Rgba {
            a: 0.65,
            ..p.accent_primary
        })
    } else {
        el
    }
}

/// 1px divider inside a popover menu (`menu_divider` token), with a small
/// vertical margin inside the menu's `p(4px)` padding.
pub fn menu_divider(p: &ThemeTokens) -> Div {
    div().h(px(1.0)).w_full().my(px(4.0)).bg(p.menu_divider)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{ColorSchemeId, ThemeMode, palette};
    use gpui::{point, size};

    fn dark_tokens() -> &'static ThemeTokens {
        palette(ColorSchemeId::Default, ThemeMode::Dark)
    }

    #[test]
    fn sidebar_row_bg_active_hover_idle_distinct() {
        let p = dark_tokens();
        let idle = sidebar_row_bg(false, false, p);
        let hover = sidebar_row_bg(false, true, p);
        let active = sidebar_row_bg(true, false, p);
        let active_hover = sidebar_row_bg(true, true, p);

        // Idle is fully transparent; hover/active tint text_primary at 5%/10%.
        assert_eq!(idle.a, 0.0);
        assert!((hover.a - 0.05).abs() < 1e-4, "hover alpha {}", hover.a);
        assert!((active.a - 0.10).abs() < 1e-4, "active alpha {}", active.a);
        for tinted in [hover, active, active_hover] {
            assert_eq!(tinted.r, p.text_primary.r);
            assert_eq!(tinted.g, p.text_primary.g);
            assert_eq!(tinted.b, p.text_primary.b);
        }
        // All three states must be visually distinct.
        assert_ne!(idle.a, hover.a);
        assert_ne!(hover.a, active.a);
        assert_ne!(idle.a, active.a);
        // Active wins over hover.
        assert_eq!(active_hover.a, active.a);
    }

    #[test]
    fn clamp_menu_position_keeps_menu_inside_viewport() {
        let window = size(px(800.0), px(600.0));
        let menu = size(px(254.0), px(220.0));
        let margin = 8.0f32;

        // Anchor near the bottom-right corner: menu must shift left and flip up.
        let (x, y) = clamp_menu_position(point(px(760.0), px(560.0)), window, menu);
        let fx = f32::from(x);
        let fy = f32::from(y);
        assert!(fx >= margin - 0.001, "x {fx} below margin");
        assert!(fy >= margin - 0.001, "y {fy} below margin");
        assert!(
            fx + 254.0 <= 800.0 - margin + 0.001,
            "menu right edge {} overflows",
            fx + 254.0
        );
        assert!(
            fy + 220.0 <= 600.0 - margin + 0.001,
            "menu bottom edge {} overflows",
            fy + 220.0
        );
        // It flipped above the anchor rather than overflowing the bottom.
        assert!(fy + 220.0 <= 560.0 + 0.001);

        // Plenty of room: the anchor position is preserved.
        let (x2, y2) = clamp_menu_position(point(px(100.0), px(120.0)), window, menu);
        assert_eq!(x2, px(100.0));
        assert_eq!(y2, px(120.0));

        // Not enough room above to flip: clamp inside below the anchor.
        let tall_menu = size(px(254.0), px(400.0));
        let (_x3, y3) = clamp_menu_position(point(px(400.0), px(300.0)), window, tall_menu);
        let fy3 = f32::from(y3);
        assert!(fy3 >= margin - 0.001, "y3 {fy3} below margin");
        assert!(
            fy3 + 400.0 <= 600.0 - margin + 0.001,
            "tall menu bottom {} overflows",
            fy3 + 400.0
        );
    }

    #[test]
    fn resolve_session_status_indicator_matches_go_semantics() {
        assert_eq!(
            resolve_session_status_indicator(SessionStatus::Running, false),
            SessionStatusIndicator::Spinner(StatusSpinnerTone::Running)
        );
        assert_eq!(
            resolve_session_status_indicator(SessionStatus::Running, true),
            SessionStatusIndicator::Spinner(StatusSpinnerTone::Subagent)
        );
        // WaitingPermission wins even when waiting_subagents is true.
        assert_eq!(
            resolve_session_status_indicator(SessionStatus::WaitingPermission, false),
            SessionStatusIndicator::Spinner(StatusSpinnerTone::Warn)
        );
        assert_eq!(
            resolve_session_status_indicator(SessionStatus::WaitingPermission, true),
            SessionStatusIndicator::Spinner(StatusSpinnerTone::Warn)
        );
        assert_eq!(
            resolve_session_status_indicator(SessionStatus::Error, false),
            SessionStatusIndicator::ErrorBadge
        );
        assert_eq!(
            resolve_session_status_indicator(SessionStatus::Idle, false),
            SessionStatusIndicator::Hidden
        );
        assert_eq!(
            resolve_session_status_indicator(SessionStatus::Idle, true),
            SessionStatusIndicator::Hidden
        );
    }

    #[test]
    fn resolve_subagent_status_indicator_prioritizes_live_and_pending_permissions() {
        let base = SubagentInfo {
            id: "sub-1".into(),
            parent_id: "p-1".into(),
            name: "Worker".into(),
            role: String::new(),
            status: SessionStatus::Idle,
            summary: String::new(),
            activity: String::new(),
            has_pending_permission: false,
            updated_at_ms: 0,
            nesting_depth: 1,
            parent_step_index: None,
            spawn_order: 0,
        };
        assert_eq!(
            resolve_subagent_status_indicator(&base, false),
            SessionStatusIndicator::Hidden
        );
        assert_eq!(
            resolve_subagent_status_indicator(&base, true),
            SessionStatusIndicator::Spinner(StatusSpinnerTone::Warn)
        );
        let mut pending = base.clone();
        pending.has_pending_permission = true;
        assert_eq!(
            resolve_subagent_status_indicator(&pending, false),
            SessionStatusIndicator::Spinner(StatusSpinnerTone::Warn)
        );
        let mut running = base.clone();
        running.status = SessionStatus::Running;
        assert_eq!(
            resolve_subagent_status_indicator(&running, false),
            SessionStatusIndicator::Spinner(StatusSpinnerTone::Running)
        );
        let mut errored = base;
        errored.status = SessionStatus::Error;
        assert_eq!(
            resolve_subagent_status_indicator(&errored, false),
            SessionStatusIndicator::ErrorBadge
        );
    }

    #[test]
    fn status_spinner_color_maps_distinct_theme_tokens_in_dark_and_light() {
        for mode in [ThemeMode::Dark, ThemeMode::Light] {
            let p = palette(ColorSchemeId::Default, mode);
            assert_eq!(
                status_spinner_color(StatusSpinnerTone::Running, p),
                p.status_positive
            );
            assert_eq!(
                status_spinner_color(StatusSpinnerTone::Subagent, p),
                p.accent_primary
            );
            assert_eq!(
                status_spinner_color(StatusSpinnerTone::Warn, p),
                p.accent_amber
            );
            assert_ne!(
                status_spinner_color(StatusSpinnerTone::Running, p),
                status_spinner_color(StatusSpinnerTone::Subagent, p)
            );
            assert_ne!(
                status_spinner_color(StatusSpinnerTone::Running, p),
                status_spinner_color(StatusSpinnerTone::Warn, p)
            );
        }
    }

    #[test]
    fn format_tooltip_with_shortcut_handles_present_and_empty_shortcuts() {
        assert_eq!(
            format_tooltip_with_shortcut("Hide sidebar", Some("⌘B")),
            "Hide sidebar (⌘B)"
        );
        assert_eq!(
            format_tooltip_with_shortcut("More tools", None),
            "More tools"
        );
        assert_eq!(
            format_tooltip_with_shortcut("  Refresh diff  ", Some("   ")),
            "Refresh diff"
        );
    }
}
