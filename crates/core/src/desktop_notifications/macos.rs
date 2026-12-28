use std::sync::Arc;

use super::{
    DesktopNotificationAction, DesktopNotificationBackend, DesktopNotificationPayload,
    DesktopNotificationPermission,
};

#[cfg(any(target_os = "macos", test))]
const NOTIF_PERM_DEV_FALLBACK: i32 = 4;
#[cfg(any(target_os = "macos", test))]
const NOTIF_PERM_UNAVAILABLE: i32 = 5;

#[cfg(any(target_os = "macos", test))]
const NOTIF_EVENT_PERMISSION: i32 = 1;
#[cfg(any(target_os = "macos", test))]
const NOTIF_EVENT_CLICKED: i32 = 2;
#[cfg(any(target_os = "macos", test))]
const NOTIF_EVENT_ERROR: i32 = 3;

/// Maps native macOS notification permission codes (`0..=4`) into [`DesktopNotificationPermission`].
pub fn permission_code_to_status(code: i32) -> DesktopNotificationPermission {
    match code {
        0 => DesktopNotificationPermission::NotDetermined,
        1 => DesktopNotificationPermission::Authorized,
        2 => DesktopNotificationPermission::Denied,
        3 => DesktopNotificationPermission::Provisional,
        4 => DesktopNotificationPermission::DevFallback,
        _ => DesktopNotificationPermission::Unavailable,
    }
}

/// Decodes a callback emitted by the native Objective-C bridge into a [`DesktopNotificationAction`].
#[cfg(any(target_os = "macos", test))]
fn decode_callback_event(kind: i32, code: i32, text: &str) -> Option<DesktopNotificationAction> {
    match kind {
        NOTIF_EVENT_PERMISSION => Some(DesktopNotificationAction::PermissionUpdated(
            permission_code_to_status(code),
        )),
        NOTIF_EVENT_CLICKED => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(DesktopNotificationAction::Clicked {
                    session_id: trimmed.to_string(),
                })
            }
        }
        NOTIF_EVENT_ERROR => Some(DesktopNotificationAction::DeliveryFailed {
            message: if text.trim().is_empty() {
                "Failed to deliver desktop notification.".to_string()
            } else {
                text.to_string()
            },
        }),
        _ => None,
    }
}

/// Builds `osascript` arguments passing notification text via `argv` to avoid AppleScript interpolation.
pub fn build_osascript_args(payload: &DesktopNotificationPayload) -> Vec<String> {
    let script = if payload.sound {
        "on run argv\n    display notification (item 3 of argv) with title (item 1 of argv) subtitle (item 2 of argv) sound name \"default\"\nend run"
    } else {
        "on run argv\n    display notification (item 3 of argv) with title (item 1 of argv) subtitle (item 2 of argv)\nend run"
    };
    vec![
        "-e".to_string(),
        script.to_string(),
        "--".to_string(),
        payload.title.clone(),
        payload.subtitle.clone(),
        payload.body.clone(),
    ]
}

#[cfg(target_os = "macos")]
mod platform {
    use std::borrow::Cow;
    use std::ffi::{CStr, CString, c_char, c_void};
    use std::process::Command;
    use std::sync::atomic::{AtomicI32, Ordering};
    use std::sync::{Arc, Mutex};

    use super::{
        NOTIF_EVENT_PERMISSION, NOTIF_PERM_DEV_FALLBACK, NOTIF_PERM_UNAVAILABLE,
        build_osascript_args, decode_callback_event, permission_code_to_status,
    };
    use crate::desktop_notifications::{
        DesktopNotificationAction, DesktopNotificationBackend, DesktopNotificationEventSink,
        DesktopNotificationPayload, DesktopNotificationPermission,
    };

    const NOTIF_PERM_NOT_DETERMINED: i32 = 0;

    type AdNotifCallback =
        extern "C" fn(ctx: *mut c_void, kind: i32, code: i32, text: *const c_char);

    unsafe extern "C" {
        fn ad_notif_is_bundled_app() -> i32;
        fn ad_notif_create(ctx: *mut c_void, cb: AdNotifCallback) -> *mut c_void;
        fn ad_notif_destroy(handle: *mut c_void);
        fn ad_notif_refresh_permission(handle: *mut c_void);
        fn ad_notif_request_permission(handle: *mut c_void);
        fn ad_notif_deliver(
            handle: *mut c_void,
            id_utf8: *const c_char,
            title_utf8: *const c_char,
            subtitle_utf8: *const c_char,
            body_utf8: *const c_char,
            sound: i32,
            session_id_utf8: *const c_char,
        );
    }

    struct CallbackState {
        sink: Mutex<Option<DesktopNotificationEventSink>>,
        cached_permission: AtomicI32,
    }

    fn prepare_callback_dispatch(
        ctx: *mut c_void,
        kind: i32,
        code: i32,
        text: *const c_char,
    ) -> Option<(DesktopNotificationEventSink, DesktopNotificationAction)> {
        if ctx.is_null() {
            return None;
        }
        // SAFETY: `ctx` was created with `Arc::into_raw` and remains valid for the duration
        // of this helper. Returning owned clones ensures `&CallbackState` ends before a
        // potentially re-entrant `sink(action)` call runs.
        let state = unsafe { &*(ctx as *const CallbackState) };
        if kind == NOTIF_EVENT_PERMISSION {
            state.cached_permission.store(code, Ordering::Release);
        }
        let decoded_text = if text.is_null() {
            Cow::Borrowed("")
        } else {
            // SAFETY: Objective-C guarantees `text` is a valid NUL-terminated UTF-8
            // string for the duration of this callback.
            unsafe { CStr::from_ptr(text) }.to_string_lossy()
        };
        let action = decode_callback_event(kind, code, &decoded_text)?;
        let sink = state
            .sink
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()?;
        Some((sink, action))
    }

    extern "C" fn notif_trampoline(ctx: *mut c_void, kind: i32, code: i32, text: *const c_char) {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if let Some((sink, action)) = prepare_callback_dispatch(ctx, kind, code, text) {
                sink(action);
            }
        }));
    }

    /// Native macOS `UNUserNotificationCenter` backend with unbundled `osascript` fallback.
    pub struct MacOsNotificationBackend {
        handle: *mut c_void,
        ctx_ptr: *const CallbackState,
        bundled: bool,
    }

    // SAFETY: The Objective-C handle serializes mutable access on an internal dispatch queue,
    // and `ctx_ptr` points to a `Send + Sync` `CallbackState` reclaimed only in `Drop` after
    // `ad_notif_destroy` returns synchronously.
    unsafe impl Send for MacOsNotificationBackend {}
    unsafe impl Sync for MacOsNotificationBackend {}

    impl MacOsNotificationBackend {
        pub fn new() -> Self {
            // SAFETY: `ad_notif_is_bundled_app` only inspects `NSBundle.mainBundle`.
            let bundled = unsafe { ad_notif_is_bundled_app() } != 0;
            let initial_perm = if bundled {
                NOTIF_PERM_NOT_DETERMINED
            } else {
                NOTIF_PERM_DEV_FALLBACK
            };
            let ctx = Arc::new(CallbackState {
                sink: Mutex::new(None),
                cached_permission: AtomicI32::new(initial_perm),
            });
            let ctx_ptr = Arc::into_raw(ctx);
            let handle = if bundled {
                // SAFETY: `ctx_ptr` stays alive until `Drop` finishes `ad_notif_destroy`.
                let created = unsafe { ad_notif_create(ctx_ptr as *mut c_void, notif_trampoline) };
                if created.is_null() {
                    // SAFETY: `ctx_ptr` is valid for the lifetime of `self`.
                    unsafe { &*ctx_ptr }
                        .cached_permission
                        .store(NOTIF_PERM_UNAVAILABLE, Ordering::Release);
                }
                created
            } else {
                std::ptr::null_mut()
            };
            Self {
                handle,
                ctx_ptr,
                bundled,
            }
        }

        fn clone_sink(&self) -> Option<DesktopNotificationEventSink> {
            if self.ctx_ptr.is_null() {
                return None;
            }
            // SAFETY: `ctx_ptr` remains valid for the entire lifetime of `self`.
            let state = unsafe { &*self.ctx_ptr };
            state
                .sink
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
        }

        fn emit_failure(&self, message: String) {
            if let Some(sink) = self.clone_sink() {
                sink(DesktopNotificationAction::DeliveryFailed { message });
            }
        }
    }

    impl Default for MacOsNotificationBackend {
        fn default() -> Self {
            Self::new()
        }
    }

    impl DesktopNotificationBackend for MacOsNotificationBackend {
        fn permission_status(&self) -> DesktopNotificationPermission {
            if self.ctx_ptr.is_null() {
                return DesktopNotificationPermission::Unavailable;
            }
            // SAFETY: `ctx_ptr` remains valid for the entire lifetime of `self`.
            let code = unsafe { &*self.ctx_ptr }
                .cached_permission
                .load(Ordering::Acquire);
            permission_code_to_status(code)
        }

        fn is_bundled_app(&self) -> bool {
            self.bundled
        }

        fn set_event_sink(&self, sink: DesktopNotificationEventSink) {
            if self.ctx_ptr.is_null() {
                return;
            }
            // SAFETY: `ctx_ptr` remains valid for the entire lifetime of `self`.
            let state = unsafe { &*self.ctx_ptr };
            *state
                .sink
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(sink);
        }

        fn refresh_permission(&self) {
            if !self.bundled || self.handle.is_null() {
                return;
            }
            // SAFETY: `self.handle` is a live handle created by `ad_notif_create`.
            unsafe { ad_notif_refresh_permission(self.handle) };
        }

        fn request_permission(&self) {
            if !self.bundled || self.handle.is_null() {
                return;
            }
            // SAFETY: `self.handle` is a live handle created by `ad_notif_create`.
            unsafe { ad_notif_request_permission(self.handle) };
        }

        fn deliver(&self, payload: DesktopNotificationPayload) {
            if !self.bundled {
                let sink = self.clone_sink();
                let args = build_osascript_args(&payload);
                std::thread::spawn(move || {
                    let result = Command::new("osascript").args(args).output();
                    match result {
                        Ok(output) if output.status.success() => {}
                        Ok(output) => {
                            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                            let message = if stderr.is_empty() {
                                format!("osascript exited with status {}.", output.status)
                            } else {
                                format!("osascript failed: {stderr}")
                            };
                            if let Some(sink) = sink {
                                sink(DesktopNotificationAction::DeliveryFailed { message });
                            }
                        }
                        Err(err) => {
                            if let Some(sink) = sink {
                                sink(DesktopNotificationAction::DeliveryFailed {
                                    message: format!("Failed to run osascript: {err}"),
                                });
                            }
                        }
                    }
                });
                return;
            }

            if self.handle.is_null() {
                self.emit_failure("Desktop notifications failed to initialize.".to_string());
                return;
            }

            let Ok(id) = CString::new(payload.identifier) else {
                self.emit_failure("Notification identifier contains a NUL byte.".to_string());
                return;
            };
            let Ok(title) = CString::new(payload.title) else {
                self.emit_failure("Notification title contains a NUL byte.".to_string());
                return;
            };
            let Ok(subtitle) = CString::new(payload.subtitle) else {
                self.emit_failure("Notification subtitle contains a NUL byte.".to_string());
                return;
            };
            let Ok(body) = CString::new(payload.body) else {
                self.emit_failure("Notification body contains a NUL byte.".to_string());
                return;
            };
            let session_id = match payload.session_id {
                Some(s) => match CString::new(s) {
                    Ok(cstr) => Some(cstr),
                    Err(_) => {
                        self.emit_failure(
                            "Notification session ID contains a NUL byte.".to_string(),
                        );
                        return;
                    }
                },
                None => None,
            };
            let session_ptr = session_id.as_ref().map_or(std::ptr::null(), |s| s.as_ptr());

            // SAFETY: `self.handle` is live and all CString pointers remain valid for this call
            // (Objective-C copies them to `NSString` instances before returning).
            unsafe {
                ad_notif_deliver(
                    self.handle,
                    id.as_ptr(),
                    title.as_ptr(),
                    subtitle.as_ptr(),
                    body.as_ptr(),
                    i32::from(payload.sound),
                    session_ptr,
                );
            }
        }

        fn open_system_settings(&self) -> Result<(), String> {
            let mut child = Command::new("open")
                .arg("x-apple.systempreferences:com.apple.Notifications-Settings.extension")
                .spawn()
                .map_err(|err| format!("Failed to open System Settings: {err}"))?;
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            Ok(())
        }
    }

    impl Drop for MacOsNotificationBackend {
        fn drop(&mut self) {
            if !self.handle.is_null() {
                // SAFETY: Blocks synchronously on the Objective-C serial queue until the
                // delegate is cleared, callbacks drain, and pointers are nulled.
                unsafe { ad_notif_destroy(self.handle) };
                self.handle = std::ptr::null_mut();
            }
            if !self.ctx_ptr.is_null() {
                // SAFETY: `ad_notif_destroy` has returned, so no Objective-C callbacks can
                // reference `ctx_ptr`. Clear the sink and reclaim the `Arc`.
                let state = unsafe { Arc::from_raw(self.ctx_ptr) };
                *state
                    .sink
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
                self.ctx_ptr = std::ptr::null();
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::sync::{Arc, Weak};

        #[test]
        fn trampoline_allows_reentrant_drop_of_last_backend_arc() {
            let backend = Arc::new(MacOsNotificationBackend::new());
            let weak: Weak<MacOsNotificationBackend> = Arc::downgrade(&backend);
            let ctx_ptr = backend.ctx_ptr;
            let holder = Arc::new(Mutex::new(Some(backend)));
            let observed = Arc::new(Mutex::new(None));
            let dropped_reentrantly = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let observed_clone = observed.clone();
            let holder_clone = holder.clone();
            let weak_clone = weak.clone();
            let dropped_clone = dropped_reentrantly.clone();

            if let Some(b) = weak.upgrade() {
                b.set_event_sink(Arc::new(move |action| {
                    // Drop the final strong Arc<MacOsNotificationBackend> re-entrantly inside sink.
                    drop(holder_clone.lock().unwrap().take());
                    dropped_clone.store(weak_clone.upgrade().is_none(), Ordering::Release);
                    *observed_clone.lock().unwrap() = Some(action);
                }));
            }

            notif_trampoline(
                ctx_ptr as *mut c_void,
                NOTIF_EVENT_PERMISSION,
                2,
                std::ptr::null(),
            );
            assert!(dropped_reentrantly.load(Ordering::Acquire));
            assert!(weak.upgrade().is_none());
            assert_eq!(
                *observed.lock().unwrap(),
                Some(DesktopNotificationAction::PermissionUpdated(
                    DesktopNotificationPermission::Denied
                ))
            );
        }
    }
}

#[cfg(target_os = "macos")]
pub use platform::MacOsNotificationBackend;

#[cfg(not(target_os = "macos"))]
struct StubNotificationBackend;

#[cfg(not(target_os = "macos"))]
impl DesktopNotificationBackend for StubNotificationBackend {
    fn permission_status(&self) -> DesktopNotificationPermission {
        DesktopNotificationPermission::Unavailable
    }

    fn is_bundled_app(&self) -> bool {
        false
    }

    fn set_event_sink(&self, _sink: super::DesktopNotificationEventSink) {}

    fn refresh_permission(&self) {}

    fn request_permission(&self) {}

    fn deliver(&self, _payload: DesktopNotificationPayload) {}

    fn open_system_settings(&self) -> Result<(), String> {
        Err("Desktop notifications are only supported on macOS.".to_string())
    }
}

/// Returns the platform default [`DesktopNotificationBackend`].
pub fn default_desktop_notification_backend() -> Arc<dyn DesktopNotificationBackend> {
    #[cfg(target_os = "macos")]
    {
        Arc::new(MacOsNotificationBackend::new())
    }
    #[cfg(not(target_os = "macos"))]
    {
        Arc::new(StubNotificationBackend)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permission_code_and_callback_event_decoding() {
        assert_eq!(
            permission_code_to_status(0),
            DesktopNotificationPermission::NotDetermined
        );
        assert_eq!(
            permission_code_to_status(1),
            DesktopNotificationPermission::Authorized
        );
        assert_eq!(
            permission_code_to_status(2),
            DesktopNotificationPermission::Denied
        );
        assert_eq!(
            permission_code_to_status(3),
            DesktopNotificationPermission::Provisional
        );
        assert_eq!(
            permission_code_to_status(4),
            DesktopNotificationPermission::DevFallback
        );
        assert_eq!(
            permission_code_to_status(99),
            DesktopNotificationPermission::Unavailable
        );

        assert_eq!(
            decode_callback_event(NOTIF_EVENT_CLICKED, 0, "sess-123"),
            Some(DesktopNotificationAction::Clicked {
                session_id: "sess-123".into()
            })
        );
        assert_eq!(
            decode_callback_event(NOTIF_EVENT_CLICKED, 0, "sess-123")
                .and_then(|action| action.click_target()),
            Some(
                crate::desktop_notifications::DesktopNotificationClickTarget::LegacySession {
                    session_id: "sess-123".into(),
                }
            )
        );
        assert_eq!(
            decode_callback_event(NOTIF_EVENT_CLICKED, 0, "notif:rec-42")
                .and_then(|action| action.click_target()),
            Some(
                crate::desktop_notifications::DesktopNotificationClickTarget::NotificationRecord {
                    notification_id: "rec-42".into(),
                }
            )
        );
        assert_eq!(decode_callback_event(NOTIF_EVENT_CLICKED, 0, "   "), None);
        assert_eq!(
            decode_callback_event(NOTIF_EVENT_PERMISSION, 2, ""),
            Some(DesktopNotificationAction::PermissionUpdated(
                DesktopNotificationPermission::Denied
            ))
        );
        assert_eq!(
            decode_callback_event(NOTIF_EVENT_ERROR, 0, "Blocked"),
            Some(DesktopNotificationAction::DeliveryFailed {
                message: "Blocked".into()
            })
        );
        assert_eq!(
            decode_callback_event(NOTIF_EVENT_ERROR, 0, "  "),
            Some(DesktopNotificationAction::DeliveryFailed {
                message: "Failed to deliver desktop notification.".into()
            })
        );
        assert_eq!(decode_callback_event(99, 0, ""), None);
    }

    #[test]
    fn build_osascript_args_passes_user_strings_as_argv_without_interpolation() {
        let payload = DesktopNotificationPayload {
            identifier: "err-1".into(),
            title: r#"Agent "error" \ test"#.into(),
            subtitle: "proj · task".into(),
            body: "Line 1 \"quoted\"".into(),
            sound: true,
            session_id: Some("s-1".into()),
        };
        let args = build_osascript_args(&payload);
        assert_eq!(args[0], "-e");
        assert!(args[1].contains("on run argv"));
        assert!(args[1].contains("sound name \"default\""));
        assert!(!args[1].contains("quoted"));
        assert_eq!(args[2], "--");
        assert_eq!(args[3], payload.title);
        assert_eq!(args[4], payload.subtitle);
        assert_eq!(args[5], payload.body);

        let silent = DesktopNotificationPayload {
            sound: false,
            ..payload
        };
        let silent_args = build_osascript_args(&silent);
        assert!(!silent_args[1].contains("sound name"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_backend_is_safe_outside_app_bundle_under_cargo_test() {
        let backend = default_desktop_notification_backend();
        assert!(!backend.is_bundled_app());
        assert_eq!(
            backend.permission_status(),
            DesktopNotificationPermission::DevFallback
        );
        // Must not crash or throw ObjC exceptions when refreshing/requesting outside `.app`.
        backend.refresh_permission();
        backend.request_permission();
    }
}
