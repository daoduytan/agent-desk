use std::sync::Arc;

#[cfg(any(target_os = "macos", test))]
use crate::voice::engine::SttEvent;
use crate::voice::engine::{DesktopSttBackend, SttPermissionStatus};
use crate::voice::settings::VoiceLang;

#[cfg(any(target_os = "macos", test))]
const STT_EVENT_INTERIM: i32 = 1;
#[cfg(any(target_os = "macos", test))]
const STT_EVENT_FINAL: i32 = 2;
#[cfg(any(target_os = "macos", test))]
const STT_EVENT_ERROR: i32 = 3;
#[cfg(any(target_os = "macos", test))]
const STT_EVENT_STOPPED: i32 = 4;
#[cfg(any(target_os = "macos", test))]
const STT_EVENT_PERMISSION: i32 = 5;

/// Maps native macOS permission status codes (`0..=5`) into [`SttPermissionStatus`].
pub fn permission_code_to_status(code: i32) -> SttPermissionStatus {
    match code {
        0 => SttPermissionStatus::NotDetermined,
        1 => SttPermissionStatus::Authorized,
        2 => SttPermissionStatus::MicDenied,
        3 => SttPermissionStatus::SpeechDenied,
        4 => SttPermissionStatus::Restricted,
        _ => SttPermissionStatus::Unavailable,
    }
}

/// Returns the BCP-47 locale tag passed to `SFSpeechRecognizer` for `lang`.
pub fn locale_tag_for_lang(lang: VoiceLang) -> &'static str {
    lang.as_bcp47()
}

/// Translates a non-zero `ad_stt_start` return code into a user-facing error message.
pub fn start_error_message(code: i32, permission: SttPermissionStatus) -> String {
    match code {
        -2 => match permission {
            SttPermissionStatus::MicDenied => {
                "Microphone access is denied. Enable it in System Settings → Privacy & Security → Microphone.".to_string()
            }
            SttPermissionStatus::SpeechDenied => {
                "Speech Recognition access is denied. Enable it in System Settings → Privacy & Security → Speech Recognition.".to_string()
            }
            SttPermissionStatus::Restricted => {
                "Microphone or Speech Recognition is restricted on this Mac.".to_string()
            }
            SttPermissionStatus::NotDetermined => {
                "Microphone and Speech Recognition permissions are required before listening.".to_string()
            }
            _ => "Speech recognition is unavailable.".to_string(),
        },
        -3 => "Speech recognizer is unavailable for the selected language.".to_string(),
        -4 => "No microphone input is available or the audio format is invalid.".to_string(),
        -5 => "Failed to start audio capture for speech recognition.".to_string(),
        _ => "Native speech recognition failed to start.".to_string(),
    }
}

#[cfg(any(target_os = "macos", test))]
fn decode_callback_event(generation: u64, kind: i32, code: i32, text: &str) -> Option<SttEvent> {
    match kind {
        STT_EVENT_INTERIM => Some(SttEvent::Interim {
            generation,
            text: text.to_string(),
        }),
        STT_EVENT_FINAL => Some(SttEvent::Final {
            generation,
            text: text.to_string(),
        }),
        STT_EVENT_ERROR => Some(SttEvent::Error {
            generation,
            message: if text.is_empty() {
                "Speech recognition failed.".to_string()
            } else {
                text.to_string()
            },
        }),
        STT_EVENT_STOPPED => Some(SttEvent::ListeningChanged {
            generation,
            listening: false,
        }),
        STT_EVENT_PERMISSION => Some(SttEvent::PermissionUpdated(permission_code_to_status(code))),
        _ => None,
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use std::borrow::Cow;
    use std::ffi::{CStr, CString, c_char, c_void};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};

    use crate::voice::engine::{DesktopSttBackend, SttEventSink, SttPermissionStatus};
    use crate::voice::settings::VoiceLang;

    use super::{
        decode_callback_event, locale_tag_for_lang, permission_code_to_status, start_error_message,
    };

    type AdSttCallback =
        extern "C" fn(ctx: *mut c_void, generation: u64, kind: i32, code: i32, text: *const c_char);

    unsafe extern "C" {
        fn ad_stt_create(ctx: *mut c_void, cb: AdSttCallback) -> *mut c_void;
        fn ad_stt_destroy(handle: *mut c_void);
        fn ad_stt_permission_status() -> i32;
        fn ad_stt_request_permissions(handle: *mut c_void, generation: u64);
        fn ad_stt_start(handle: *mut c_void, generation: u64, locale_utf8: *const c_char) -> i32;
        fn ad_stt_stop(handle: *mut c_void, generation: u64, discard_result: i32);
    }

    struct CallbackState {
        sink: Mutex<Option<SttEventSink>>,
    }

    extern "C" fn stt_trampoline(
        ctx: *mut c_void,
        generation: u64,
        kind: i32,
        code: i32,
        text: *const c_char,
    ) {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if ctx.is_null() {
                return;
            }
            // SAFETY: `ctx` was created with `Arc::into_raw` and remains valid until
            // `Drop` finishes synchronous `ad_stt_destroy`.
            let state = unsafe { &*(ctx as *const CallbackState) };
            let decoded_text = if text.is_null() {
                Cow::Borrowed("")
            } else {
                // SAFETY: Objective-C guarantees `text` is a valid NUL-terminated UTF-8
                // string for the duration of this callback.
                unsafe { CStr::from_ptr(text) }.to_string_lossy()
            };
            let Some(event) = decode_callback_event(generation, kind, code, &decoded_text) else {
                return;
            };
            let sink = state
                .sink
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
            if let Some(sink) = sink {
                sink(event);
            }
        }));
    }

    /// Native macOS `Speech.framework` + `AVAudioEngine` STT backend.
    pub struct MacOsSpeechSttBackend {
        handle: *mut c_void,
        ctx_ptr: *const CallbackState,
        permission_req_gen: AtomicU64,
    }

    // SAFETY: The Objective-C handle serializes all mutable access on an internal dispatch
    // queue, and `ctx_ptr` points to a `Send + Sync` `CallbackState` reclaimed only in `Drop`
    // after `ad_stt_destroy` returns synchronously.
    unsafe impl Send for MacOsSpeechSttBackend {}
    unsafe impl Sync for MacOsSpeechSttBackend {}

    impl MacOsSpeechSttBackend {
        pub fn new() -> Self {
            let ctx = Arc::new(CallbackState {
                sink: Mutex::new(None),
            });
            let ctx_ptr = Arc::into_raw(ctx);
            // SAFETY: `ctx_ptr` remains alive until `Drop` finishes `ad_stt_destroy`.
            let handle = unsafe { ad_stt_create(ctx_ptr as *mut c_void, stt_trampoline) };
            Self {
                handle,
                ctx_ptr,
                permission_req_gen: AtomicU64::new(0),
            }
        }
    }

    impl Default for MacOsSpeechSttBackend {
        fn default() -> Self {
            Self::new()
        }
    }

    impl DesktopSttBackend for MacOsSpeechSttBackend {
        fn is_supported(&self) -> bool {
            !self.handle.is_null()
        }

        fn permission_status(&self) -> SttPermissionStatus {
            // SAFETY: `ad_stt_permission_status` reads system authorization state only.
            permission_code_to_status(unsafe { ad_stt_permission_status() })
        }

        fn set_event_sink(&self, sink: SttEventSink) {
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

        fn request_permissions(&self) {
            if self.handle.is_null() {
                return;
            }
            let generation = self
                .permission_req_gen
                .fetch_add(1, Ordering::Relaxed)
                .saturating_add(1);
            // SAFETY: `self.handle` is a live handle created by `ad_stt_create`.
            unsafe { ad_stt_request_permissions(self.handle, generation) };
        }

        fn start(&self, generation: u64, lang: VoiceLang) -> Result<(), String> {
            if self.handle.is_null() {
                return Err("Native speech recognition failed to initialize.".to_string());
            }
            let locale = CString::new(locale_tag_for_lang(lang))
                .map_err(|err| format!("Invalid locale tag: {err}"))?;
            // SAFETY: `self.handle` is live and `locale.as_ptr()` is valid for the call.
            let rc = unsafe { ad_stt_start(self.handle, generation, locale.as_ptr()) };
            if rc == 0 {
                Ok(())
            } else {
                Err(start_error_message(rc, self.permission_status()))
            }
        }

        fn stop(&self, discard_result: bool) {
            if self.handle.is_null() {
                return;
            }
            // SAFETY: `self.handle` is a live handle created by `ad_stt_create`.
            unsafe { ad_stt_stop(self.handle, 0, i32::from(discard_result)) };
        }
    }

    impl Drop for MacOsSpeechSttBackend {
        fn drop(&mut self) {
            if !self.handle.is_null() {
                // SAFETY: Blocks synchronously on the Objective-C serial queue until
                // capture/recognition stops and callback pointers are cleared.
                unsafe { ad_stt_destroy(self.handle) };
                self.handle = std::ptr::null_mut();
            }
            if !self.ctx_ptr.is_null() {
                // SAFETY: `ad_stt_destroy` has returned, so no further callbacks can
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
}

#[cfg(target_os = "macos")]
pub use platform::MacOsSpeechSttBackend;

/// Returns the platform default [`DesktopSttBackend`].
pub fn default_desktop_stt_backend() -> Arc<dyn DesktopSttBackend> {
    #[cfg(target_os = "macos")]
    {
        Arc::new(MacOsSpeechSttBackend::new())
    }
    #[cfg(not(target_os = "macos"))]
    {
        Arc::new(crate::voice::engine::NoopSttBackend)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::voice::engine::NoopSttBackend;

    #[test]
    fn permission_code_to_status_maps_all_codes() {
        assert_eq!(
            permission_code_to_status(0),
            SttPermissionStatus::NotDetermined
        );
        assert_eq!(
            permission_code_to_status(1),
            SttPermissionStatus::Authorized
        );
        assert_eq!(permission_code_to_status(2), SttPermissionStatus::MicDenied);
        assert_eq!(
            permission_code_to_status(3),
            SttPermissionStatus::SpeechDenied
        );
        assert_eq!(
            permission_code_to_status(4),
            SttPermissionStatus::Restricted
        );
        assert_eq!(
            permission_code_to_status(5),
            SttPermissionStatus::Unavailable
        );
        assert_eq!(
            permission_code_to_status(-1),
            SttPermissionStatus::Unavailable
        );
        assert_eq!(
            permission_code_to_status(99),
            SttPermissionStatus::Unavailable
        );
    }

    #[test]
    fn locale_tag_for_lang_returns_bcp47_tags() {
        assert_eq!(locale_tag_for_lang(VoiceLang::ViVn), "vi-VN");
        assert_eq!(locale_tag_for_lang(VoiceLang::EnUs), "en-US");
    }

    #[test]
    fn decode_callback_event_maps_expected_kinds() {
        assert_eq!(
            decode_callback_event(7, STT_EVENT_INTERIM, 0, "hello"),
            Some(SttEvent::Interim {
                generation: 7,
                text: "hello".to_string()
            })
        );
        assert_eq!(
            decode_callback_event(7, STT_EVENT_FINAL, 0, "approve"),
            Some(SttEvent::Final {
                generation: 7,
                text: "approve".to_string()
            })
        );
        assert_eq!(
            decode_callback_event(7, STT_EVENT_ERROR, 0, ""),
            Some(SttEvent::Error {
                generation: 7,
                message: "Speech recognition failed.".to_string()
            })
        );
        assert_eq!(
            decode_callback_event(7, STT_EVENT_STOPPED, 0, ""),
            Some(SttEvent::ListeningChanged {
                generation: 7,
                listening: false
            })
        );
        assert_eq!(
            decode_callback_event(7, STT_EVENT_PERMISSION, 1, ""),
            Some(SttEvent::PermissionUpdated(SttPermissionStatus::Authorized))
        );
        assert_eq!(decode_callback_event(7, 99, 0, ""), None);
    }

    #[test]
    fn start_error_message_reflects_permission_and_device_codes() {
        assert!(start_error_message(-2, SttPermissionStatus::MicDenied).contains("Microphone"));
        assert!(
            start_error_message(-2, SttPermissionStatus::SpeechDenied)
                .contains("Speech Recognition")
        );
        assert!(start_error_message(-3, SttPermissionStatus::Authorized).contains("unavailable"));
        assert!(start_error_message(-4, SttPermissionStatus::Authorized).contains("microphone"));
        assert!(start_error_message(-5, SttPermissionStatus::Authorized).contains("audio capture"));
    }

    #[test]
    fn noop_stt_backend_is_safe_and_unsupported() {
        let noop = NoopSttBackend;
        assert!(!noop.is_supported());
        assert_eq!(noop.permission_status(), SttPermissionStatus::Unavailable);
        noop.set_event_sink(Arc::new(|_| {}));
        noop.request_permissions();
        assert!(noop.start(1, VoiceLang::ViVn).is_err());
        noop.stop(false);
        noop.stop(true);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_stt_backend_create_stop_drop_without_opening_mic() {
        let backend = default_desktop_stt_backend();
        assert!(backend.is_supported());
        backend.set_event_sink(Arc::new(|_| {}));
        backend.stop(true);
        drop(backend);
    }
}
