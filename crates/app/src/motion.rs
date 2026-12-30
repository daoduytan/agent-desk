//! Shared motion tokens, pure interpolation helpers, and sidebar transition
//! state for the desktop GPUI shell.
//!
//! All numeric helpers and [`SidebarTransition`] are pure Rust so they can be
//! unit-tested without a GPU window. GPUI animation builders at the bottom wrap
//! the built-in `gpui 0.2.2` `Animation` / `AnimationExt::with_animation` API
//! with crisp, restrained macOS/Linear timings (no bounce).

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui::{
    Animation, AnimationElement, AnimationExt, ElementId, IntoElement, Styled, pulsating_between,
    px,
};

static WINDOW_ACTIVE: AtomicBool = AtomicBool::new(true);

/// Updates whether the main desktop window is currently active/focused.
/// Returns `true` when the value changed from the previous state.
pub fn set_window_active(active: bool) -> bool {
    WINDOW_ACTIVE.swap(active, Ordering::Relaxed) != active
}

/// Returns whether repeating animations (spinners, running pulses) should run.
/// Pauses GPU animation frame requests while the window is unfocused to prevent
/// sustained background CPU usage.
pub fn should_animate_repeating() -> bool {
    WINDOW_ACTIVE.load(Ordering::Relaxed)
}

/// Pure helper deciding whether a running status dot should pulse.
pub fn should_pulse_running_dot(is_running: bool, window_active: bool) -> bool {
    is_running && window_active
}

/// Micro-feedback duration (e.g., `"Copied"` badge).
pub const MICRO_MS: u64 = 110;
/// Dropdown, popover, and context-menu enter duration.
pub const OVERLAY_MS: u64 = 140;
/// Modal dialog enter duration.
pub const MODAL_MS: u64 = 160;
/// Layout transitions (Sidebar open/close, Diff split enter, mode switch).
pub const LAYOUT_MS: u64 = 190;
/// Subtle repeating pulse period for running-agent status dots.
pub const PULSE_MS: u64 = 1400;
/// Repeating rotation period for session status spinners (matches Go reference).
pub const SPINNER_MS: u64 = 750;
/// Repeating rotation period for the composer stop button ring spinner (matches Go reference).
pub const COMPOSER_STOP_SPIN_MS: u64 = 1150;

/// Restrained vertical offset for dropdown/popover enter motion (px).
pub const OVERLAY_OFFSET_Y: f32 = 4.0;
/// Restrained vertical offset for modal enter motion (px).
pub const MODAL_OFFSET_Y: f32 = 8.0;
/// Restrained offset for micro feedback motion (px).
pub const MICRO_OFFSET_Y: f32 = 2.0;

/// Clamps `t` into `[0.0, 1.0]`; `NaN` becomes `0.0`.
pub fn clamp_unit(t: f32) -> f32 {
    if t.is_nan() { 0.0 } else { t.clamp(0.0, 1.0) }
}

/// Linear interpolation between `from` and `to`, clamping `t` into `[0.0, 1.0]`.
pub fn lerp(from: f32, to: f32, t: f32) -> f32 {
    let t = clamp_unit(t);
    let from = if from.is_finite() { from } else { 0.0 };
    let to = if to.is_finite() { to } else { 0.0 };
    from + (to - from) * t
}

/// Pure `ease_out_quint` curve: `1 - (1 - t)^5`, clamped to `[0.0, 1.0]`.
pub fn ease_out_quint_f32(t: f32) -> f32 {
    let t = clamp_unit(t);
    let inv = 1.0 - t;
    1.0 - inv * inv * inv * inv * inv
}

/// Opacity progression for enter animations (`0.0 -> 1.0`).
pub fn fade_opacity(delta: f32) -> f32 {
    clamp_unit(delta)
}

/// Offset progression from `distance_px` down to `0.0` as `delta` goes `0.0 -> 1.0`.
pub fn slide_offset_px(delta: f32, distance_px: f32) -> f32 {
    if !distance_px.is_finite() {
        return 0.0;
    }
    lerp(distance_px, 0.0, delta)
}

/// Interpolated Sidebar width during open/close animations; never negative.
pub fn sidebar_anim_width(from_w: f32, to_w: f32, delta: f32) -> f32 {
    lerp(from_w, to_w, delta).max(0.0)
}

/// Opacity for Sidebar content during slide open/close so text fades cleanly
/// instead of clipping abruptly near `0px`.
pub fn sidebar_content_opacity(from_w: f32, to_w: f32, target_w: f32, delta: f32) -> f32 {
    let target = if target_w.is_finite() && target_w > 1.0 {
        target_w
    } else {
        return clamp_unit(delta);
    };
    let current = sidebar_anim_width(from_w, to_w, delta);
    clamp_unit(current / target)
}

/// Lifecycle phase of the animated Sidebar column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SidebarTransitionPhase {
    #[default]
    Idle,
    Opening,
    Closing,
}

/// Generation-guarded transition state for Sidebar open/close animations.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SidebarTransition {
    pub phase: SidebarTransitionPhase,
    pub generation: u64,
    pub from_width: f32,
    pub to_width: f32,
}

impl SidebarTransition {
    /// Starts an opening slide from `0.0` to `target_width` and returns the
    /// generation token for its completion timer.
    pub fn start_open(&mut self, target_width: f32) -> u64 {
        let target = if target_width.is_finite() {
            target_width.max(0.0)
        } else {
            0.0
        };
        self.generation = self.generation.saturating_add(1);
        self.phase = SidebarTransitionPhase::Opening;
        self.from_width = 0.0;
        self.to_width = target;
        self.generation
    }

    /// Starts a closing slide from `current_width` to `0.0` and returns the
    /// generation token for its completion timer.
    pub fn start_close(&mut self, current_width: f32) -> u64 {
        let current = if current_width.is_finite() {
            current_width.max(0.0)
        } else {
            0.0
        };
        self.generation = self.generation.saturating_add(1);
        self.phase = SidebarTransitionPhase::Closing;
        self.from_width = current;
        self.to_width = 0.0;
        self.generation
    }

    /// Marks the transition idle only if `generation` matches the active one.
    /// Returns `true` when state changed so the caller can call `cx.notify()`.
    pub fn finish_if_current(&mut self, generation: u64) -> bool {
        if self.generation == generation && self.phase != SidebarTransitionPhase::Idle {
            self.phase = SidebarTransitionPhase::Idle;
            true
        } else {
            false
        }
    }

    pub fn is_animating(&self) -> bool {
        self.phase != SidebarTransitionPhase::Idle
    }
}

/// Returns `true` when Column 1 should stay mounted in the render tree:
/// whenever expanded, or while a closing slide animation is still running.
pub fn should_render_sidebar(collapsed: bool, transition: &SidebarTransition) -> bool {
    !collapsed || transition.phase == SidebarTransitionPhase::Closing
}

/// Unique `ElementId` per sidebar toggle generation so GPUI restarts the
/// animation cleanly from `delta = 0.0`.
pub fn sidebar_animation_id(generation: u64) -> ElementId {
    ElementId::Name(format!("anim-sidebar-{generation}").into())
}

pub fn layout_animation() -> Animation {
    Animation::new(Duration::from_millis(LAYOUT_MS)).with_easing(ease_out_quint_f32)
}

pub fn overlay_animation() -> Animation {
    Animation::new(Duration::from_millis(OVERLAY_MS)).with_easing(ease_out_quint_f32)
}

pub fn modal_animation() -> Animation {
    Animation::new(Duration::from_millis(MODAL_MS)).with_easing(ease_out_quint_f32)
}

pub fn micro_animation() -> Animation {
    Animation::new(Duration::from_millis(MICRO_MS)).with_easing(ease_out_quint_f32)
}

/// Maps a normalized animation delta in `[0.0, 1.0]` to radians in `[0.0, TAU]`.
/// Non-finite (`NaN`) or out-of-range deltas are clamped safely.
pub fn spinner_rotation_radians(delta: f32) -> f32 {
    clamp_unit(delta) * std::f32::consts::TAU
}

pub fn running_pulse_animation() -> Animation {
    Animation::new(Duration::from_millis(PULSE_MS))
        .repeat()
        .with_easing(pulsating_between(0.45, 1.0))
}

pub fn spinner_rotation_animation() -> Animation {
    Animation::new(Duration::from_millis(SPINNER_MS)).repeat()
}

pub fn composer_stop_spin_animation() -> Animation {
    Animation::new(Duration::from_millis(COMPOSER_STOP_SPIN_MS)).repeat()
}

/// Crisp enter animation for dropdowns, popovers, context menus, and reveals.
pub fn with_overlay_enter<E: IntoElement + Styled + 'static>(
    el: E,
    id: impl Into<ElementId>,
) -> AnimationElement<E> {
    el.with_animation(id, overlay_animation(), |this, delta| {
        this.opacity(fade_opacity(delta))
            .mt(px(slide_offset_px(delta, OVERLAY_OFFSET_Y)))
    })
}

/// Crisp enter animation for modal dialog cards.
pub fn with_modal_enter<E: IntoElement + Styled + 'static>(
    el: E,
    id: impl Into<ElementId>,
) -> AnimationElement<E> {
    el.with_animation(id, modal_animation(), |this, delta| {
        this.opacity(fade_opacity(delta))
            .mt(px(slide_offset_px(delta, MODAL_OFFSET_Y)))
    })
}

/// Restrained fade-in for major panes (Diff split pane, `ChatViewMode` switch)
/// without shifting sibling layout bounds.
pub fn with_panel_enter<E: IntoElement + Styled + 'static>(
    el: E,
    id: impl Into<ElementId>,
) -> AnimationElement<E> {
    el.with_animation(id, layout_animation(), |this, delta| {
        this.opacity(fade_opacity(delta))
    })
}

/// Fast micro feedback enter (e.g., `"Copied"` badge).
pub fn with_micro_enter<E: IntoElement + Styled + 'static>(
    el: E,
    id: impl Into<ElementId>,
) -> AnimationElement<E> {
    el.with_animation(id, micro_animation(), |this, delta| {
        this.opacity(fade_opacity(delta))
            .mt(px(slide_offset_px(delta, MICRO_OFFSET_Y)))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_and_lerp_handle_bounds_and_nan() {
        assert_eq!(clamp_unit(0.0), 0.0);
        assert_eq!(clamp_unit(0.5), 0.5);
        assert_eq!(clamp_unit(1.0), 1.0);
        assert_eq!(clamp_unit(-0.5), 0.0);
        assert_eq!(clamp_unit(2.0), 1.0);
        assert_eq!(clamp_unit(f32::NAN), 0.0);

        assert_eq!(lerp(10.0, 110.0, 0.0), 10.0);
        assert_eq!(lerp(10.0, 110.0, 0.5), 60.0);
        assert_eq!(lerp(10.0, 110.0, 1.0), 110.0);
        assert_eq!(lerp(10.0, 110.0, -0.5), 10.0);
        assert_eq!(lerp(10.0, 110.0, 2.0), 110.0);
        assert_eq!(lerp(10.0, 110.0, f32::NAN), 10.0);
    }

    #[test]
    fn ease_out_quint_is_monotonic_and_front_loaded() {
        assert_eq!(ease_out_quint_f32(0.0), 0.0);
        assert_eq!(ease_out_quint_f32(1.0), 1.0);
        assert_eq!(ease_out_quint_f32(-1.0), 0.0);
        assert_eq!(ease_out_quint_f32(3.0), 1.0);
        assert_eq!(ease_out_quint_f32(f32::NAN), 0.0);

        let mut prev = -1.0;
        for step in 0..=10 {
            let t = step as f32 / 10.0;
            let v = ease_out_quint_f32(t);
            assert!(v >= prev, "expected monotonic increase at t={t}");
            prev = v;
        }
        assert!(ease_out_quint_f32(0.5) > 0.5);
    }

    #[test]
    fn sidebar_width_and_opacity_never_negative_or_nan() {
        assert_eq!(sidebar_anim_width(0.0, 272.0, 0.0), 0.0);
        assert_eq!(sidebar_anim_width(0.0, 272.0, 0.5), 136.0);
        assert_eq!(sidebar_anim_width(0.0, 272.0, 1.0), 272.0);
        assert_eq!(sidebar_anim_width(-20.0, 272.0, 0.0), 0.0);
        assert_eq!(sidebar_anim_width(272.0, 0.0, f32::NAN), 272.0);

        assert_eq!(sidebar_content_opacity(0.0, 272.0, 272.0, 0.0), 0.0);
        assert_eq!(sidebar_content_opacity(0.0, 272.0, 272.0, 0.5), 0.5);
        assert_eq!(sidebar_content_opacity(0.0, 272.0, 272.0, 1.0), 1.0);
        assert_eq!(sidebar_content_opacity(272.0, 0.0, 272.0, 1.0), 0.0);
        assert_eq!(sidebar_content_opacity(272.0, 0.0, 272.0, 0.0), 1.0);
    }

    #[test]
    fn slide_offset_interpolates_to_zero() {
        assert_eq!(slide_offset_px(0.0, 8.0), 8.0);
        assert_eq!(slide_offset_px(0.5, 8.0), 4.0);
        assert_eq!(slide_offset_px(1.0, 8.0), 0.0);
        assert_eq!(slide_offset_px(0.5, f32::NAN), 0.0);
    }

    #[test]
    fn window_active_gates_repeating_animations_and_reports_changes() {
        let prev = should_animate_repeating();
        let _ = set_window_active(true);
        assert!(should_animate_repeating());
        assert!(!set_window_active(true));
        assert!(set_window_active(false));
        assert!(!should_animate_repeating());
        assert!(!set_window_active(false));
        assert!(!should_pulse_running_dot(true, false));
        assert!(!should_pulse_running_dot(false, true));
        assert!(should_pulse_running_dot(true, true));
        let _ = set_window_active(prev);
    }

    #[test]
    fn sidebar_transition_rapid_toggle_respects_generation() {
        let mut tr = SidebarTransition::default();
        assert_eq!(tr.phase, SidebarTransitionPhase::Idle);
        assert!(should_render_sidebar(false, &tr));
        assert!(!should_render_sidebar(true, &tr));

        let close_gen = tr.start_close(272.0);
        assert_eq!(tr.phase, SidebarTransitionPhase::Closing);
        assert_eq!(tr.from_width, 272.0);
        assert_eq!(tr.to_width, 0.0);
        assert!(tr.is_animating());
        assert!(should_render_sidebar(true, &tr));

        // User toggles back open before the closing timer finishes.
        let open_gen = tr.start_open(272.0);
        assert!(open_gen > close_gen);
        assert_eq!(tr.phase, SidebarTransitionPhase::Opening);
        assert_eq!(tr.from_width, 0.0);
        assert_eq!(tr.to_width, 272.0);

        // Stale close timer must be ignored.
        assert!(!tr.finish_if_current(close_gen));
        assert_eq!(tr.phase, SidebarTransitionPhase::Opening);

        // Current open timer finishes cleanly.
        assert!(tr.finish_if_current(open_gen));
        assert_eq!(tr.phase, SidebarTransitionPhase::Idle);
        assert!(!tr.is_animating());
    }

    #[test]
    fn spinner_rotation_radians_maps_unit_interval_and_clamps_invalid_deltas() {
        use std::f32::consts::{PI, TAU};
        assert_eq!(SPINNER_MS, 750);
        assert_eq!(COMPOSER_STOP_SPIN_MS, 1150);
        assert!((spinner_rotation_radians(0.0) - 0.0).abs() < 1e-6);
        assert!((spinner_rotation_radians(0.5) - PI).abs() < 1e-5);
        assert!((spinner_rotation_radians(1.0) - TAU).abs() < 1e-5);
        assert_eq!(spinner_rotation_radians(-0.25), 0.0);
        assert!((spinner_rotation_radians(2.5) - TAU).abs() < 1e-5);
        assert_eq!(spinner_rotation_radians(f32::NAN), 0.0);
    }
}
