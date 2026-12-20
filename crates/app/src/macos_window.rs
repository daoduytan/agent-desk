//! Native macOS traffic-light visibility helper.

/// Returns `true` when the native macOS traffic-light buttons should be hidden.
///
/// Fullscreen windows are managed by AppKit, so hiding is always deferred while
/// `is_fullscreen` is `true`.
pub fn should_hide_traffic_lights(sidebar_collapsed: bool, is_fullscreen: bool) -> bool {
    sidebar_collapsed && !is_fullscreen
}

/// Tracks the last applied traffic-light hidden state to avoid redundant AppKit
/// calls on every frame while still re-syncing after fullscreen transitions.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TrafficLightSyncState {
    last_hidden: Option<bool>,
}

impl TrafficLightSyncState {
    /// Returns `Some(hidden)` only when AppKit needs to be updated.
    pub fn next_hidden_update(
        &mut self,
        sidebar_collapsed: bool,
        is_fullscreen: bool,
    ) -> Option<bool> {
        if is_fullscreen {
            // Reset so returning to windowed mode always re-applies the desired state.
            self.last_hidden = None;
            return None;
        }
        let desired = should_hide_traffic_lights(sidebar_collapsed, false);
        if self.last_hidden == Some(desired) {
            return None;
        }
        self.last_hidden = Some(desired);
        Some(desired)
    }
}

/// Shows or hides the 3 standard macOS window buttons (Close, Miniaturize, Zoom)
/// on the given GPUI window. No-op on non-macOS targets.
#[cfg(target_os = "macos")]
pub fn set_traffic_lights_hidden(window: &gpui::Window, hidden: bool) {
    use objc::Message;
    use objc::runtime::{BOOL, NO, Object, Sel, YES};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let Ok(window_handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    let RawWindowHandle::AppKit(appkit) = window_handle.as_raw() else {
        return;
    };
    let ns_view = appkit.ns_view.as_ptr() as *mut Object;
    if ns_view.is_null() {
        return;
    }

    let hidden_flag: BOOL = if hidden { YES } else { NO };
    // NSWindowCloseButton = 0, NSWindowMiniaturizeButton = 1, NSWindowZoomButton = 2.
    const BUTTON_KINDS: [isize; 3] = [0, 1, 2];

    unsafe {
        let Ok(ns_window) = (*ns_view).send_message::<(), *mut Object>(Sel::register("window"), ())
        else {
            return;
        };
        if ns_window.is_null() {
            return;
        }
        let standard_button_sel = Sel::register("standardWindowButton:");
        let set_hidden_sel = Sel::register("setHidden:");
        for kind in BUTTON_KINDS {
            let Ok(button) =
                (*ns_window).send_message::<(isize,), *mut Object>(standard_button_sel, (kind,))
            else {
                continue;
            };
            if !button.is_null() {
                let _ = (*button).send_message::<(BOOL,), ()>(set_hidden_sel, (hidden_flag,));
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub fn set_traffic_lights_hidden(_window: &gpui::Window, _hidden: bool) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_hide_traffic_lights_respects_fullscreen() {
        assert!(!should_hide_traffic_lights(false, false));
        assert!(should_hide_traffic_lights(true, false));
        assert!(!should_hide_traffic_lights(false, true));
        assert!(!should_hide_traffic_lights(true, true));
    }

    #[test]
    fn traffic_light_sync_state_updates_only_on_change_and_resyncs_after_fullscreen() {
        let mut sync = TrafficLightSyncState::default();

        // First frame with persisted sidebar_collapsed = true hides immediately.
        assert_eq!(sync.next_hidden_update(true, false), Some(true));
        // Repeated frames with unchanged state do not trigger AppKit calls.
        assert_eq!(sync.next_hidden_update(true, false), None);

        // Entering fullscreen defers to AppKit (no hidden override call).
        assert_eq!(sync.next_hidden_update(true, true), None);
        // Exiting fullscreen while still collapsed re-applies hidden = true.
        assert_eq!(sync.next_hidden_update(true, false), Some(true));
        assert_eq!(sync.next_hidden_update(true, false), None);

        // Expanding sidebar shows the buttons again.
        assert_eq!(sync.next_hidden_update(false, false), Some(false));
        assert_eq!(sync.next_hidden_update(false, false), None);
    }
}
