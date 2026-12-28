use std::collections::VecDeque;
use std::io::Write;
use std::process::Child;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

use crate::voice::sanitizer::{
    DEFAULT_SPEECH_CHUNK_CHARS, sanitize_for_macos_say, split_speech_chunks,
};
use crate::voice::settings::{VoiceLang, rate_to_macos_wpm};

const MAX_SPEECH_QUEUE_SIZE: usize = 5;

/// Metadata describing an installed OS speech-synthesis voice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemVoiceInfo {
    pub id: String,
    pub name: String,
    pub locale: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpeechPriority {
    Normal,
    High,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SpeechRequest {
    pub id: String,
    pub text: String,
    pub priority: SpeechPriority,
    pub message_key: Option<String>,
    pub lang: VoiceLang,
    pub voice_id: String,
    pub rate: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpeakOutcome {
    Completed,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VoiceRuntimeEvent {
    VoicesLoaded(Vec<SystemVoiceInfo>),
    SpeechStarted {
        id: String,
        message_key: Option<String>,
    },
    SpeechFinished {
        id: String,
        completed: bool,
    },
    SpeechError {
        id: String,
        message: String,
    },
    SttPermission(SttPermissionStatus),
    SttStarted {
        generation: u64,
    },
    SttInterim {
        generation: u64,
        text: String,
    },
    SttFinal {
        generation: u64,
        text: String,
    },
    SttStopped {
        generation: u64,
    },
    SttError {
        generation: u64,
        message: String,
    },
}

/// Platform abstraction for desktop TTS synthesis (backed by `/usr/bin/say` on macOS).
pub trait DesktopTtsBackend: Send + Sync {
    fn list_voices(&self) -> Result<Vec<SystemVoiceInfo>, String>;
    fn speak(
        &self,
        text: &str,
        voice_id: Option<&str>,
        rate_wpm: u16,
    ) -> Result<SpeakOutcome, String>;
    fn stop(&self);
}

/// Combined macOS Microphone + Speech Recognition permission status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SttPermissionStatus {
    NotDetermined,
    Authorized,
    MicDenied,
    SpeechDenied,
    Restricted,
    Unavailable,
}

/// Asynchronous events emitted by a [`DesktopSttBackend`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SttEvent {
    PermissionUpdated(SttPermissionStatus),
    ListeningChanged { generation: u64, listening: bool },
    Interim { generation: u64, text: String },
    Final { generation: u64, text: String },
    Error { generation: u64, message: String },
}

/// Thread-safe callback sink receiving events from a [`DesktopSttBackend`].
pub type SttEventSink = Arc<dyn Fn(SttEvent) + Send + Sync>;

/// Platform abstraction for native desktop STT (`Speech.framework` on macOS).
pub trait DesktopSttBackend: Send + Sync {
    fn is_supported(&self) -> bool;
    fn permission_status(&self) -> SttPermissionStatus;
    fn set_event_sink(&self, sink: SttEventSink);
    fn request_permissions(&self);
    fn start(&self, generation: u64, lang: VoiceLang) -> Result<(), String>;
    fn stop(&self, discard_result: bool);
}

/// Placeholder STT backend used on non-macOS targets and hardware-free tests.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopSttBackend;

impl DesktopSttBackend for NoopSttBackend {
    fn is_supported(&self) -> bool {
        false
    }

    fn permission_status(&self) -> SttPermissionStatus {
        SttPermissionStatus::Unavailable
    }

    fn set_event_sink(&self, _sink: SttEventSink) {}

    fn request_permissions(&self) {}

    fn start(&self, _generation: u64, _lang: VoiceLang) -> Result<(), String> {
        Err("Native speech recognition is only available on macOS.".to_string())
    }

    fn stop(&self, _discard_result: bool) {}
}

/// Parses `say -v '?'` stdout lines into normalized [`SystemVoiceInfo`] entries.
pub fn parse_say_voices_output(stdout: &str) -> Vec<SystemVoiceInfo> {
    let mut voices = Vec::new();
    for raw_line in stdout.lines() {
        let before_comment = raw_line.split('#').next().unwrap_or("").trim();
        if before_comment.is_empty() {
            continue;
        }
        let Some((name_part, locale_raw)) = split_last_whitespace_token(before_comment) else {
            continue;
        };
        let name = name_part.trim();
        if name.is_empty() || !looks_like_locale(locale_raw) {
            continue;
        }
        let locale = locale_raw.replace('_', "-");
        voices.push(SystemVoiceInfo {
            id: name.to_string(),
            name: name.to_string(),
            locale,
        });
    }
    voices
}

fn split_last_whitespace_token(line: &str) -> Option<(&str, &str)> {
    let end = line.trim_end().len();
    let trimmed = &line[..end];
    let last_ws = trimmed.rfind(char::is_whitespace)?;
    let last = trimmed[last_ws..].trim();
    let prefix = trimmed[..last_ws].trim_end();
    if prefix.is_empty() || last.is_empty() {
        return None;
    }
    Some((prefix, last))
}

fn looks_like_locale(token: &str) -> bool {
    let normalized = token.replace('_', "-");
    let mut parts = normalized.split('-');
    let Some(lang) = parts.next() else {
        return false;
    };
    let Some(region) = parts.next() else {
        return false;
    };
    (2..=3).contains(&lang.len())
        && lang.chars().all(|c| c.is_ascii_alphabetic())
        && (2..=4).contains(&region.len())
        && region.chars().all(|c| c.is_ascii_alphanumeric())
}

fn is_novelty_voice(name_lower: &str) -> bool {
    matches!(
        name_lower,
        "albert"
            | "bad news"
            | "bahh"
            | "bells"
            | "boing"
            | "bubbles"
            | "cellos"
            | "good news"
            | "jester"
            | "junior"
            | "kathy"
            | "organ"
            | "ralph"
            | "superstar"
            | "trinoids"
            | "whisper"
            | "wobble"
            | "zarvox"
    )
}

fn score_system_voice(voice: &SystemVoiceInfo, lang: VoiceLang) -> i32 {
    let target = lang.as_bcp47().to_lowercase();
    let prefix = target.split('-').next().unwrap_or("");
    let voice_locale = voice.locale.to_lowercase().replace('_', "-");
    let name_lower = voice.name.to_lowercase();

    let mut score: i32 = if voice_locale == target {
        100
    } else if !prefix.is_empty()
        && (voice_locale == prefix || voice_locale.starts_with(&format!("{prefix}-")))
    {
        50
    } else {
        0
    };

    if score > 0 {
        match lang {
            VoiceLang::ViVn => {
                if name_lower.contains("linh") {
                    score = score.saturating_add(40);
                }
            }
            VoiceLang::EnUs => {
                if name_lower.contains("samantha")
                    || name_lower.contains("ava")
                    || name_lower.contains("allison")
                    || name_lower.contains("alex")
                    || name_lower.contains("nicky")
                {
                    score = score.saturating_add(40);
                }
            }
        }
        if name_lower.contains("enhanced") {
            score = score.saturating_add(25);
        }
        if name_lower.contains("premium") {
            score = score.saturating_add(30);
        }
        if is_novelty_voice(&name_lower) {
            score = score.saturating_sub(80);
        }
    }

    score
}

/// Picks an explicit voice ID when found, otherwise the highest-scoring natural voice for `lang`.
pub fn select_best_voice<'a>(
    voices: &'a [SystemVoiceInfo],
    lang: VoiceLang,
    requested_id: &str,
) -> Option<&'a SystemVoiceInfo> {
    if voices.is_empty() {
        return None;
    }
    let req = requested_id.trim();
    if !req.is_empty()
        && let Some(exact) = voices.iter().find(|v| v.id == req)
    {
        return Some(exact);
    }
    voices
        .iter()
        .max_by_key(|v| score_system_voice(v, lang))
        .filter(|v| score_system_voice(v, lang) > 0)
        .or_else(|| voices.first())
}

/// macOS TTS backend invoking `/usr/bin/say -r <wpm> [-v <voice>] -f -` via piped stdin.
#[derive(Default)]
pub struct MacOsSayBackend {
    active_child: Mutex<Option<Child>>,
    cancelled: std::sync::atomic::AtomicBool,
}

impl MacOsSayBackend {
    pub fn new() -> Self {
        Self::default()
    }

    fn kill_active_child(&self) {
        self.cancelled
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let mut guard = self
            .active_child
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(mut child) = guard.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for MacOsSayBackend {
    fn drop(&mut self) {
        self.kill_active_child();
    }
}

#[cfg(target_os = "macos")]
impl DesktopTtsBackend for MacOsSayBackend {
    fn list_voices(&self) -> Result<Vec<SystemVoiceInfo>, String> {
        let output = std::process::Command::new("/usr/bin/say")
            .args(["-v", "?"])
            .output()
            .map_err(|err| format!("Failed to run say -v '?': {err}"))?;
        if !output.status.success() {
            return Err("The say -v '?' command failed.".to_string());
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        Ok(parse_say_voices_output(&stdout))
    }

    fn speak(
        &self,
        text: &str,
        voice_id: Option<&str>,
        rate_wpm: u16,
    ) -> Result<SpeakOutcome, String> {
        let safe_text = sanitize_for_macos_say(text);
        if safe_text.is_empty() {
            return Ok(SpeakOutcome::Completed);
        }

        self.cancelled
            .store(false, std::sync::atomic::Ordering::SeqCst);
        let mut cmd = std::process::Command::new("/usr/bin/say");
        cmd.args(["-r", &rate_wpm.clamp(140, 263).to_string()]);
        if let Some(voice) = voice_id.map(str::trim).filter(|v| !v.is_empty()) {
            cmd.args(["-v", voice]);
        }
        cmd.args(["-f", "-"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());

        let mut child = cmd
            .spawn()
            .map_err(|err| format!("Failed to launch /usr/bin/say: {err}"))?;
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(safe_text.as_bytes());
            let _ = stdin.flush();
        }

        {
            let mut guard = self
                .active_child
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if self.cancelled.load(std::sync::atomic::Ordering::SeqCst) {
                let _ = child.kill();
                let _ = child.wait();
                return Ok(SpeakOutcome::Cancelled);
            }
            *guard = Some(child);
        }

        // Poll wait cleanly so stop() can take/kill/wait without blocking behind a held lock.
        loop {
            thread::sleep(std::time::Duration::from_millis(25));
            let mut guard = self
                .active_child
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let Some(child) = guard.as_mut() else {
                return Ok(SpeakOutcome::Cancelled);
            };
            match child.try_wait() {
                Ok(Some(_)) => {
                    *guard = None;
                    return if self.cancelled.load(std::sync::atomic::Ordering::SeqCst) {
                        Ok(SpeakOutcome::Cancelled)
                    } else {
                        Ok(SpeakOutcome::Completed)
                    };
                }
                Ok(None) => {
                    if self.cancelled.load(std::sync::atomic::Ordering::SeqCst) {
                        if let Some(mut taken) = guard.take() {
                            let _ = taken.kill();
                            let _ = taken.wait();
                        }
                        return Ok(SpeakOutcome::Cancelled);
                    }
                }
                Err(err) => {
                    *guard = None;
                    return Err(format!("Error waiting for say process: {err}"));
                }
            }
        }
    }

    fn stop(&self) {
        self.kill_active_child();
    }
}

#[cfg(not(target_os = "macos"))]
impl DesktopTtsBackend for MacOsSayBackend {
    fn list_voices(&self) -> Result<Vec<SystemVoiceInfo>, String> {
        Ok(Vec::new())
    }

    fn speak(
        &self,
        _text: &str,
        _voice_id: Option<&str>,
        _rate_wpm: u16,
    ) -> Result<SpeakOutcome, String> {
        Err("macOS say is only available on macOS.".to_string())
    }

    fn stop(&self) {}
}

struct SharedQueueState {
    queue: VecDeque<SpeechRequest>,
    active_priority: Option<SpeechPriority>,
    active_id: Option<String>,
    generation: u64,
    refresh_requested: bool,
    shutdown: bool,
    cached_voices: Vec<SystemVoiceInfo>,
}

/// Thread-safe desktop TTS and STT runtime running speech work off the UI thread.
pub struct DesktopVoiceRuntime {
    backend: Arc<dyn DesktopTtsBackend>,
    stt_backend: Arc<dyn DesktopSttBackend>,
    stt_generation: AtomicU64,
    stt_cancel_epoch: AtomicU64,
    // Lock ordering: always acquire `stt_ops` before `state`; never hold `state` while locking `stt_ops`.
    stt_ops: Mutex<()>,
    state: Arc<(Mutex<SharedQueueState>, Condvar)>,
    event_tx: Sender<VoiceRuntimeEvent>,
    worker: Option<JoinHandle<()>>,
}

impl DesktopVoiceRuntime {
    pub fn new(backend: Arc<dyn DesktopTtsBackend>) -> (Self, Receiver<VoiceRuntimeEvent>) {
        Self::with_stt(backend, Arc::new(NoopSttBackend))
    }

    pub fn with_stt(
        backend: Arc<dyn DesktopTtsBackend>,
        stt_backend: Arc<dyn DesktopSttBackend>,
    ) -> (Self, Receiver<VoiceRuntimeEvent>) {
        let (event_tx, event_rx) = mpsc::channel();
        let stt_tx = event_tx.clone();
        stt_backend.set_event_sink(Arc::new(move |event| {
            let mapped = match event {
                SttEvent::PermissionUpdated(status) => VoiceRuntimeEvent::SttPermission(status),
                SttEvent::ListeningChanged {
                    generation,
                    listening: true,
                } => VoiceRuntimeEvent::SttStarted { generation },
                SttEvent::ListeningChanged {
                    generation,
                    listening: false,
                } => VoiceRuntimeEvent::SttStopped { generation },
                SttEvent::Interim { generation, text } => {
                    VoiceRuntimeEvent::SttInterim { generation, text }
                }
                SttEvent::Final { generation, text } => {
                    VoiceRuntimeEvent::SttFinal { generation, text }
                }
                SttEvent::Error {
                    generation,
                    message,
                } => VoiceRuntimeEvent::SttError {
                    generation,
                    message,
                },
            };
            let _ = stt_tx.send(mapped);
        }));

        let state = Arc::new((
            Mutex::new(SharedQueueState {
                queue: VecDeque::new(),
                active_priority: None,
                active_id: None,
                generation: 0,
                refresh_requested: false,
                shutdown: false,
                cached_voices: Vec::new(),
            }),
            Condvar::new(),
        ));

        let worker_backend = Arc::clone(&backend);
        let worker_state = Arc::clone(&state);
        let worker_tx = event_tx.clone();
        let worker = thread::Builder::new()
            .name("agent-desk-voice-tts".to_string())
            .spawn(move || run_worker(worker_backend, worker_state, worker_tx))
            .ok();

        (
            Self {
                backend,
                stt_backend,
                stt_generation: AtomicU64::new(0),
                stt_cancel_epoch: AtomicU64::new(0),
                stt_ops: Mutex::new(()),
                state,
                event_tx,
                worker,
            },
            event_rx,
        )
    }

    pub fn stt_supported(&self) -> bool {
        self.stt_backend.is_supported()
    }

    pub fn stt_permission_status(&self) -> SttPermissionStatus {
        self.stt_backend.permission_status()
    }

    pub fn request_stt_permissions(&self) {
        self.stt_backend.request_permissions();
    }

    pub fn stt_cancel_epoch(&self) -> u64 {
        self.stt_cancel_epoch.load(Ordering::SeqCst)
    }

    pub fn start_listening_if_epoch(
        &self,
        lang: VoiceLang,
        expected_epoch: u64,
    ) -> Result<Option<u64>, String> {
        let _stt_guard = self.stt_ops.lock().unwrap_or_else(|e| e.into_inner());
        if self.stt_cancel_epoch.load(Ordering::SeqCst) != expected_epoch {
            return Ok(None);
        }
        let is_shutdown = {
            let (lock, _) = &*self.state;
            let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            guard.shutdown
        };
        if is_shutdown {
            return Err("Voice runtime is shutting down.".to_string());
        }

        let generation = self.next_stt_generation();
        // Barge-in: stop active and queued TTS before starting speech recognition.
        self.stop_speaking();
        self.stt_backend.start(generation, lang)?;
        Ok(Some(generation))
    }

    pub fn start_listening(&self, lang: VoiceLang) -> Result<u64, String> {
        let expected_epoch = self.stt_cancel_epoch();
        match self.start_listening_if_epoch(lang, expected_epoch)? {
            Some(generation) => Ok(generation),
            None => Err("Voice listening was cancelled.".to_string()),
        }
    }

    pub fn stop_listening(&self, discard_result: bool) {
        self.bump_stt_cancel_epoch();
        let _stt_guard = self.stt_ops.lock().unwrap_or_else(|e| e.into_inner());
        self.stt_backend.stop(discard_result);
    }

    fn bump_stt_cancel_epoch(&self) -> u64 {
        let mut current = self.stt_cancel_epoch.load(Ordering::SeqCst);
        loop {
            let next = current.saturating_add(1);
            match self.stt_cancel_epoch.compare_exchange_weak(
                current,
                next,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => return next,
                Err(observed) => current = observed,
            }
        }
    }

    fn next_stt_generation(&self) -> u64 {
        let mut current = self.stt_generation.load(Ordering::SeqCst);
        loop {
            let next = current.saturating_add(1);
            match self.stt_generation.compare_exchange_weak(
                current,
                next,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => return next,
                Err(observed) => current = observed,
            }
        }
    }

    pub fn enqueue(&self, req: SpeechRequest) {
        {
            let (lock, _) = &*self.state;
            let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            if guard.shutdown {
                return;
            }
        }
        // Echo prevention: invalidate any in-flight STT start and discard active STT
        // before enqueueing TTS playback.
        self.bump_stt_cancel_epoch();
        {
            let _stt_guard = self.stt_ops.lock().unwrap_or_else(|e| e.into_inner());
            self.stt_backend.stop(true);
        }

        let mut should_stop_backend = false;
        let mut dropped_ids = Vec::new();
        {
            let (lock, cv) = &*self.state;
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            if guard.shutdown {
                return;
            }

            if req.priority == SpeechPriority::High {
                let mut kept = VecDeque::new();
                while let Some(item) = guard.queue.pop_front() {
                    if item.priority == SpeechPriority::Normal {
                        dropped_ids.push(item.id);
                    } else {
                        kept.push_back(item);
                    }
                }
                guard.queue = kept;

                if guard.active_priority == Some(SpeechPriority::Normal) {
                    guard.generation = guard.generation.saturating_add(1);
                    should_stop_backend = true;
                }
            }

            while guard.queue.len() >= MAX_SPEECH_QUEUE_SIZE {
                if req.priority == SpeechPriority::High {
                    if let Some(evicted) = guard.queue.pop_front() {
                        dropped_ids.push(evicted.id);
                    }
                } else if let Some(idx) = guard
                    .queue
                    .iter()
                    .position(|q| q.priority == SpeechPriority::Normal)
                {
                    if let Some(evicted) = guard.queue.remove(idx) {
                        dropped_ids.push(evicted.id);
                    }
                } else {
                    dropped_ids.push(req.id);
                    cv.notify_all();
                    drop(guard);
                    for id in dropped_ids {
                        let _ = self.event_tx.send(VoiceRuntimeEvent::SpeechFinished {
                            id,
                            completed: false,
                        });
                    }
                    return;
                }
            }

            guard.queue.push_back(req);
            cv.notify_all();
        }

        if should_stop_backend {
            self.backend.stop();
        }
        for id in dropped_ids {
            let _ = self.event_tx.send(VoiceRuntimeEvent::SpeechFinished {
                id,
                completed: false,
            });
        }
    }

    pub fn stop_speaking(&self) {
        let mut dropped_ids = Vec::new();
        {
            let (lock, cv) = &*self.state;
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            guard.generation = guard.generation.saturating_add(1);
            while let Some(item) = guard.queue.pop_front() {
                dropped_ids.push(item.id);
            }
            cv.notify_all();
        }
        self.backend.stop();
        for id in dropped_ids {
            let _ = self.event_tx.send(VoiceRuntimeEvent::SpeechFinished {
                id,
                completed: false,
            });
        }
    }

    pub fn refresh_voices(&self) {
        let (lock, cv) = &*self.state;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        if guard.shutdown {
            return;
        }
        guard.refresh_requested = true;
        cv.notify_all();
    }
}

impl Drop for DesktopVoiceRuntime {
    fn drop(&mut self) {
        {
            let (lock, cv) = &*self.state;
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            guard.shutdown = true;
            guard.generation = guard.generation.saturating_add(1);
            guard.queue.clear();
            cv.notify_all();
        }
        self.bump_stt_cancel_epoch();
        {
            let _stt_guard = self.stt_ops.lock().unwrap_or_else(|e| e.into_inner());
            self.stt_backend.stop(true);
        }
        self.backend.stop();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

enum WorkerAction {
    RefreshVoices,
    Speak {
        req: SpeechRequest,
        generation: u64,
        cached_voices: Vec<SystemVoiceInfo>,
    },
    Exit,
}

fn run_worker(
    backend: Arc<dyn DesktopTtsBackend>,
    state: Arc<(Mutex<SharedQueueState>, Condvar)>,
    event_tx: Sender<VoiceRuntimeEvent>,
) {
    loop {
        let action = {
            let (lock, cv) = &*state;
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if guard.shutdown {
                    break WorkerAction::Exit;
                }
                if guard.refresh_requested {
                    guard.refresh_requested = false;
                    break WorkerAction::RefreshVoices;
                }
                if let Some(req) = guard.queue.pop_front() {
                    guard.active_priority = Some(req.priority);
                    guard.active_id = Some(req.id.clone());
                    break WorkerAction::Speak {
                        req,
                        generation: guard.generation,
                        cached_voices: guard.cached_voices.clone(),
                    };
                }
                guard = cv.wait(guard).unwrap_or_else(|e| e.into_inner());
            }
        };

        match action {
            WorkerAction::Exit => break,
            WorkerAction::RefreshVoices => {
                if let Ok(voices) = backend.list_voices() {
                    {
                        let (lock, _) = &*state;
                        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                        guard.cached_voices = voices.clone();
                    }
                    let _ = event_tx.send(VoiceRuntimeEvent::VoicesLoaded(voices));
                }
            }
            WorkerAction::Speak {
                req,
                generation,
                cached_voices,
            } => {
                let chunks = split_speech_chunks(&req.text, DEFAULT_SPEECH_CHUNK_CHARS);
                if chunks.is_empty() {
                    clear_active(&state);
                    let _ = event_tx.send(VoiceRuntimeEvent::SpeechFinished {
                        id: req.id,
                        completed: true,
                    });
                    continue;
                }

                let resolved_voice = select_best_voice(&cached_voices, req.lang, &req.voice_id)
                    .map(|v| v.id.as_str())
                    .or_else(|| (!req.voice_id.trim().is_empty()).then_some(req.voice_id.trim()));
                let rate_wpm = rate_to_macos_wpm(req.rate);

                let _ = event_tx.send(VoiceRuntimeEvent::SpeechStarted {
                    id: req.id.clone(),
                    message_key: req.message_key.clone(),
                });

                let mut completed = true;
                for chunk in chunks {
                    if is_cancelled_or_shutdown(&state, generation) {
                        completed = false;
                        break;
                    }
                    let safe_chunk = sanitize_for_macos_say(&chunk);
                    if safe_chunk.is_empty() {
                        continue;
                    }
                    match backend.speak(&safe_chunk, resolved_voice, rate_wpm) {
                        Ok(SpeakOutcome::Completed) => {
                            if is_cancelled_or_shutdown(&state, generation) {
                                completed = false;
                                break;
                            }
                        }
                        Ok(SpeakOutcome::Cancelled) => {
                            completed = false;
                            break;
                        }
                        Err(err) => {
                            completed = false;
                            let _ = event_tx.send(VoiceRuntimeEvent::SpeechError {
                                id: req.id.clone(),
                                message: err,
                            });
                            break;
                        }
                    }
                }

                clear_active(&state);
                let _ = event_tx.send(VoiceRuntimeEvent::SpeechFinished {
                    id: req.id,
                    completed,
                });
            }
        }
    }
}

fn is_cancelled_or_shutdown(
    state: &Arc<(Mutex<SharedQueueState>, Condvar)>,
    generation: u64,
) -> bool {
    let (lock, _) = &**state;
    let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    guard.shutdown || guard.generation != generation
}

fn clear_active(state: &Arc<(Mutex<SharedQueueState>, Condvar)>) {
    let (lock, _) = &**state;
    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    guard.active_priority = None;
    guard.active_id = None;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    #[test]
    fn parse_say_voices_output_handles_multiword_names_and_locales() {
        let sample = "\
Albert              en_US    # I have a frog in my throat.
Bad News            en_US    # I sure like being inside this fancy computer
Good News           en_US    # Congratulations
Linh                vi_VN    # Xin chào, tên tôi là Linh.
Samantha            en_US    # Hello, my name is Samantha.

malformed line without locale
";
        let voices = parse_say_voices_output(sample);
        assert_eq!(voices.len(), 5);
        assert_eq!(voices[0].id, "Albert");
        assert_eq!(voices[0].locale, "en-US");
        assert_eq!(voices[1].name, "Bad News");
        assert_eq!(voices[2].name, "Good News");
        assert_eq!(voices[3].id, "Linh");
        assert_eq!(voices[3].locale, "vi-VN");
        assert_eq!(voices[4].name, "Samantha");
    }

    #[test]
    fn select_best_voice_avoids_novelty_voices_for_default_en_us() {
        let voices = vec![
            SystemVoiceInfo {
                id: "Albert".to_string(),
                name: "Albert".to_string(),
                locale: "en-US".to_string(),
            },
            SystemVoiceInfo {
                id: "Bad News".to_string(),
                name: "Bad News".to_string(),
                locale: "en-US".to_string(),
            },
            SystemVoiceInfo {
                id: "Samantha".to_string(),
                name: "Samantha".to_string(),
                locale: "en-US".to_string(),
            },
            SystemVoiceInfo {
                id: "Linh".to_string(),
                name: "Linh".to_string(),
                locale: "vi-VN".to_string(),
            },
        ];
        assert_eq!(
            select_best_voice(&voices, VoiceLang::EnUs, "").map(|v| v.id.as_str()),
            Some("Samantha")
        );
        assert_eq!(
            select_best_voice(&voices, VoiceLang::ViVn, "").map(|v| v.id.as_str()),
            Some("Linh")
        );
        assert_eq!(
            select_best_voice(&voices, VoiceLang::EnUs, "Bad News").map(|v| v.id.as_str()),
            Some("Bad News")
        );
    }

    type FakeTtsGate = Arc<(Mutex<bool>, std::sync::Condvar)>;

    struct FakeTts {
        voices: Vec<SystemVoiceInfo>,
        spoken_tx: mpsc::Sender<String>,
        stop_tx: mpsc::Sender<()>,
        gate: FakeTtsGate,
        block_first: Arc<std::sync::atomic::AtomicBool>,
        cancelled: Arc<std::sync::atomic::AtomicBool>,
        call_log: Option<Arc<Mutex<Vec<String>>>>,
    }

    impl FakeTts {
        fn new(
            spoken_tx: mpsc::Sender<String>,
            stop_tx: mpsc::Sender<()>,
        ) -> (Self, FakeTtsGate, Arc<std::sync::atomic::AtomicBool>) {
            Self::with_log(spoken_tx, stop_tx, None)
        }

        fn with_log(
            spoken_tx: mpsc::Sender<String>,
            stop_tx: mpsc::Sender<()>,
            call_log: Option<Arc<Mutex<Vec<String>>>>,
        ) -> (Self, FakeTtsGate, Arc<std::sync::atomic::AtomicBool>) {
            let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
            let block_first = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
            (
                Self {
                    voices: vec![SystemVoiceInfo {
                        id: "Linh".to_string(),
                        name: "Linh".to_string(),
                        locale: "vi-VN".to_string(),
                    }],
                    spoken_tx,
                    stop_tx,
                    gate: Arc::clone(&gate),
                    block_first: Arc::clone(&block_first),
                    cancelled,
                    call_log,
                },
                gate,
                block_first,
            )
        }
    }

    impl DesktopTtsBackend for FakeTts {
        fn list_voices(&self) -> Result<Vec<SystemVoiceInfo>, String> {
            Ok(self.voices.clone())
        }

        fn speak(
            &self,
            text: &str,
            _voice_id: Option<&str>,
            _rate_wpm: u16,
        ) -> Result<SpeakOutcome, String> {
            self.cancelled
                .store(false, std::sync::atomic::Ordering::SeqCst);
            if let Some(log) = &self.call_log {
                log.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(format!("tts:speak:{text}"));
            }
            let _ = self.spoken_tx.send(text.to_string());
            if self
                .block_first
                .swap(false, std::sync::atomic::Ordering::SeqCst)
            {
                let (lock, cv) = &*self.gate;
                let mut open = lock.lock().unwrap_or_else(|e| e.into_inner());
                let deadline = Instant::now() + Duration::from_secs(2);
                while !*open && !self.cancelled.load(std::sync::atomic::Ordering::SeqCst) {
                    let rem = deadline.saturating_duration_since(Instant::now());
                    if rem.is_zero() {
                        break;
                    }
                    let (next, _) = cv
                        .wait_timeout(open, rem)
                        .unwrap_or_else(|e| e.into_inner());
                    open = next;
                }
            }
            if self.cancelled.load(std::sync::atomic::Ordering::SeqCst) {
                Ok(SpeakOutcome::Cancelled)
            } else {
                Ok(SpeakOutcome::Completed)
            }
        }

        fn stop(&self) {
            self.cancelled
                .store(true, std::sync::atomic::Ordering::SeqCst);
            if let Some(log) = &self.call_log {
                log.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push("tts:stop".to_string());
            }
            let (lock, cv) = &*self.gate;
            let mut open = lock.lock().unwrap_or_else(|e| e.into_inner());
            *open = true;
            cv.notify_all();
            let _ = self.stop_tx.send(());
        }
    }

    struct FakeStt {
        supported: bool,
        permission: Mutex<SttPermissionStatus>,
        sink: Mutex<Option<SttEventSink>>,
        start_error: Mutex<Option<String>>,
        call_log: Arc<Mutex<Vec<String>>>,
    }

    impl FakeStt {
        fn new(call_log: Arc<Mutex<Vec<String>>>) -> Self {
            Self {
                supported: true,
                permission: Mutex::new(SttPermissionStatus::NotDetermined),
                sink: Mutex::new(None),
                start_error: Mutex::new(None),
                call_log,
            }
        }

        fn emit(&self, event: SttEvent) {
            if let Some(sink) = self.sink.lock().unwrap_or_else(|e| e.into_inner()).clone() {
                sink(event);
            }
        }

        fn set_start_error(&self, err: Option<String>) {
            *self.start_error.lock().unwrap_or_else(|e| e.into_inner()) = err;
        }
    }

    impl DesktopSttBackend for FakeStt {
        fn is_supported(&self) -> bool {
            self.supported
        }

        fn permission_status(&self) -> SttPermissionStatus {
            *self.permission.lock().unwrap_or_else(|e| e.into_inner())
        }

        fn set_event_sink(&self, sink: SttEventSink) {
            *self.sink.lock().unwrap_or_else(|e| e.into_inner()) = Some(sink);
        }

        fn request_permissions(&self) {
            self.call_log
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push("stt:request_permissions".to_string());
        }

        fn start(&self, generation: u64, lang: VoiceLang) -> Result<(), String> {
            self.call_log
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(format!("stt:start:{generation}:{}", lang.as_bcp47()));
            if let Some(err) = self
                .start_error
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
            {
                return Err(err);
            }
            Ok(())
        }

        fn stop(&self, discard_result: bool) {
            self.call_log
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(format!("stt:stop:{discard_result}"));
        }
    }

    fn req(id: &str, text: &str, priority: SpeechPriority) -> SpeechRequest {
        SpeechRequest {
            id: id.to_string(),
            text: text.to_string(),
            priority,
            message_key: None,
            lang: VoiceLang::ViVn,
            voice_id: String::new(),
            rate: 1.05,
        }
    }

    #[test]
    fn runtime_plays_chunks_sequentially_and_emits_lifecycle_events() {
        let (spoken_tx, spoken_rx) = mpsc::channel();
        let (stop_tx, _stop_rx) = mpsc::channel();
        let (tts, _gate, _block) = FakeTts::new(spoken_tx, stop_tx);
        let (rt, events) = DesktopVoiceRuntime::new(Arc::new(tts));

        let long_text = format!("{}. {}.", "a".repeat(150), "b".repeat(150));
        rt.enqueue(req("r1", &long_text, SpeechPriority::Normal));

        let c1 = spoken_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let c2 = spoken_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(c1.chars().count() <= 180);
        assert!(c2.chars().count() <= 180);

        let e1 = events.recv_timeout(Duration::from_secs(2)).unwrap();
        let e2 = events.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(
            e1,
            VoiceRuntimeEvent::SpeechStarted {
                id: "r1".to_string(),
                message_key: None
            }
        );
        assert_eq!(
            e2,
            VoiceRuntimeEvent::SpeechFinished {
                id: "r1".to_string(),
                completed: true
            }
        );
    }

    #[test]
    fn runtime_high_priority_preempts_normal_and_drops_queued_normals() {
        let (spoken_tx, spoken_rx) = mpsc::channel();
        let (stop_tx, stop_rx) = mpsc::channel();
        let (tts, _gate, block_first) = FakeTts::new(spoken_tx, stop_tx);
        block_first.store(true, std::sync::atomic::Ordering::SeqCst);
        let (rt, events) = DesktopVoiceRuntime::new(Arc::new(tts));

        rt.enqueue(req("n1", "first normal", SpeechPriority::Normal));
        assert_eq!(
            spoken_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            "first normal"
        );
        rt.enqueue(req("n2", "queued normal", SpeechPriority::Normal));
        rt.enqueue(req("h1", "urgent high", SpeechPriority::High));
        rt.enqueue(req("h2", "second high", SpeechPriority::High));

        stop_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(
            spoken_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            "urgent high"
        );
        assert_eq!(
            spoken_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            "second high"
        );

        let mut finished = Vec::new();
        for _ in 0..8 {
            if let Ok(ev) = events.recv_timeout(Duration::from_millis(500)) {
                if matches!(ev, VoiceRuntimeEvent::SpeechFinished { .. }) {
                    finished.push(ev);
                }
            } else {
                break;
            }
        }
        assert!(finished.contains(&VoiceRuntimeEvent::SpeechFinished {
            id: "n1".to_string(),
            completed: false
        }));
        assert!(finished.contains(&VoiceRuntimeEvent::SpeechFinished {
            id: "h1".to_string(),
            completed: true
        }));
        assert!(finished.contains(&VoiceRuntimeEvent::SpeechFinished {
            id: "h2".to_string(),
            completed: true
        }));
    }

    #[test]
    fn runtime_stop_speaking_refresh_voices_noop_stt_and_drop() {
        let (spoken_tx, spoken_rx) = mpsc::channel();
        let (stop_tx, stop_rx) = mpsc::channel();
        let (tts, _gate, block_first) = FakeTts::new(spoken_tx, stop_tx);
        block_first.store(true, std::sync::atomic::Ordering::SeqCst);
        let (rt, events) = DesktopVoiceRuntime::new(Arc::new(tts));

        rt.refresh_voices();
        let loaded = events.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(matches!(loaded, VoiceRuntimeEvent::VoicesLoaded(v) if v.len() == 1));

        rt.enqueue(req("n1", "blocked", SpeechPriority::Normal));
        let _ = spoken_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        rt.stop_speaking();
        stop_rx.recv_timeout(Duration::from_secs(2)).unwrap();

        let noop = NoopSttBackend;
        assert!(!noop.is_supported());
        assert_eq!(noop.permission_status(), SttPermissionStatus::Unavailable);
        assert!(noop.start(1, VoiceLang::EnUs).is_err());
        noop.stop(true);
        drop(rt);
    }

    #[test]
    fn runtime_stt_barge_in_stops_tts_before_starting_stt_and_increments_generation() {
        let call_log = Arc::new(Mutex::new(Vec::new()));
        let (spoken_tx, spoken_rx) = mpsc::channel();
        let (stop_tx, stop_rx) = mpsc::channel();
        let (tts, _gate, block_first) =
            FakeTts::with_log(spoken_tx, stop_tx, Some(Arc::clone(&call_log)));
        block_first.store(true, std::sync::atomic::Ordering::SeqCst);
        let stt = Arc::new(FakeStt::new(Arc::clone(&call_log)));
        let (rt, events) = DesktopVoiceRuntime::with_stt(Arc::new(tts), stt);

        assert!(rt.stt_supported());
        assert_eq!(
            rt.stt_permission_status(),
            SttPermissionStatus::NotDetermined
        );

        rt.enqueue(req("n1", "blocking speech", SpeechPriority::Normal));
        assert_eq!(
            spoken_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            "blocking speech"
        );
        call_log.lock().unwrap_or_else(|e| e.into_inner()).clear();

        let g1 = rt.start_listening(VoiceLang::ViVn).unwrap();
        assert_eq!(g1, 1);
        stop_rx.recv_timeout(Duration::from_secs(2)).unwrap();

        let mut saw_cancelled = false;
        for _ in 0..4 {
            if let Ok(ev) = events.recv_timeout(Duration::from_millis(500)) {
                if ev
                    == (VoiceRuntimeEvent::SpeechFinished {
                        id: "n1".to_string(),
                        completed: false,
                    })
                {
                    saw_cancelled = true;
                    break;
                }
            } else {
                break;
            }
        }
        assert!(saw_cancelled);

        let g2 = rt.start_listening(VoiceLang::EnUs).unwrap();
        assert_eq!(g2, 2);
        rt.stop_listening(false);
        rt.request_stt_permissions();

        let log = call_log.lock().unwrap_or_else(|e| e.into_inner()).clone();
        assert_eq!(
            log,
            vec![
                "tts:stop",
                "stt:start:1:vi-VN",
                "tts:stop",
                "stt:start:2:en-US",
                "stt:stop:false",
                "stt:request_permissions",
            ]
        );
    }

    #[test]
    fn runtime_tts_enqueue_stops_active_stt_with_discard_for_echo_prevention() {
        let call_log = Arc::new(Mutex::new(Vec::new()));
        let (spoken_tx, spoken_rx) = mpsc::channel();
        let (stop_tx, _stop_rx) = mpsc::channel();
        let (tts, _gate, _block_first) =
            FakeTts::with_log(spoken_tx, stop_tx, Some(Arc::clone(&call_log)));
        let stt = Arc::new(FakeStt::new(Arc::clone(&call_log)));
        let (rt, events) = DesktopVoiceRuntime::with_stt(Arc::new(tts), stt);

        let g1 = rt.start_listening(VoiceLang::ViVn).unwrap();
        assert_eq!(g1, 1);
        call_log.lock().unwrap_or_else(|e| e.into_inner()).clear();

        rt.enqueue(req("r1", "echo guard", SpeechPriority::Normal));
        assert_eq!(
            spoken_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            "echo guard"
        );
        let log = call_log.lock().unwrap_or_else(|e| e.into_inner()).clone();
        assert_eq!(log, vec!["stt:stop:true", "tts:speak:echo guard"]);

        assert_eq!(
            events.recv_timeout(Duration::from_secs(2)).unwrap(),
            VoiceRuntimeEvent::SpeechStarted {
                id: "r1".to_string(),
                message_key: None,
            }
        );
        assert_eq!(
            events.recv_timeout(Duration::from_secs(2)).unwrap(),
            VoiceRuntimeEvent::SpeechFinished {
                id: "r1".to_string(),
                completed: true,
            }
        );
    }

    #[test]
    fn runtime_stt_forwards_events_handles_start_error_and_stops_on_drop() {
        let call_log = Arc::new(Mutex::new(Vec::new()));
        let (spoken_tx, _spoken_rx) = mpsc::channel();
        let (stop_tx, _stop_rx) = mpsc::channel();
        let (tts, _gate, _block_first) =
            FakeTts::with_log(spoken_tx, stop_tx, Some(Arc::clone(&call_log)));
        let stt = Arc::new(FakeStt::new(Arc::clone(&call_log)));
        let (rt, events) = DesktopVoiceRuntime::with_stt(
            Arc::new(tts),
            Arc::clone(&stt) as Arc<dyn DesktopSttBackend>,
        );

        stt.emit(SttEvent::PermissionUpdated(SttPermissionStatus::Authorized));
        stt.emit(SttEvent::ListeningChanged {
            generation: 1,
            listening: true,
        });
        stt.emit(SttEvent::Interim {
            generation: 1,
            text: "xin".to_string(),
        });
        stt.emit(SttEvent::Final {
            generation: 1,
            text: "xin chào".to_string(),
        });
        stt.emit(SttEvent::ListeningChanged {
            generation: 1,
            listening: false,
        });
        stt.emit(SttEvent::Error {
            generation: 2,
            message: "mic busy".to_string(),
        });

        let received: Vec<VoiceRuntimeEvent> = (0..6)
            .map(|_| events.recv_timeout(Duration::from_secs(2)).unwrap())
            .collect();
        assert_eq!(
            received,
            vec![
                VoiceRuntimeEvent::SttPermission(SttPermissionStatus::Authorized),
                VoiceRuntimeEvent::SttStarted { generation: 1 },
                VoiceRuntimeEvent::SttInterim {
                    generation: 1,
                    text: "xin".to_string(),
                },
                VoiceRuntimeEvent::SttFinal {
                    generation: 1,
                    text: "xin chào".to_string(),
                },
                VoiceRuntimeEvent::SttStopped { generation: 1 },
                VoiceRuntimeEvent::SttError {
                    generation: 2,
                    message: "mic busy".to_string(),
                },
            ]
        );

        stt.set_start_error(Some("no microphone".to_string()));
        assert_eq!(
            rt.start_listening(VoiceLang::EnUs).unwrap_err(),
            "no microphone"
        );

        call_log.lock().unwrap_or_else(|e| e.into_inner()).clear();
        drop(rt);
        let log = call_log.lock().unwrap_or_else(|e| e.into_inner()).clone();
        assert!(log.contains(&"stt:stop:true".to_string()));
        assert!(log.contains(&"tts:stop".to_string()));

        let (s2, _sr2) = mpsc::channel();
        let (st2, _str2) = mpsc::channel();
        let (tts2, _g2, _b2) = FakeTts::new(s2, st2);
        let (default_rt, _ev2) = DesktopVoiceRuntime::new(Arc::new(tts2));
        assert!(!default_rt.stt_supported());
        assert_eq!(
            default_rt.stt_permission_status(),
            SttPermissionStatus::Unavailable
        );
        assert!(default_rt.start_listening(VoiceLang::EnUs).is_err());
    }

    #[test]
    fn runtime_start_listening_if_epoch_aborts_after_stop_or_enqueue_bump() {
        let call_log = Arc::new(Mutex::new(Vec::new()));
        let (spoken_tx, spoken_rx) = mpsc::channel();
        let (stop_tx, _stop_rx) = mpsc::channel();
        let (tts, _gate, _block_first) =
            FakeTts::with_log(spoken_tx, stop_tx, Some(Arc::clone(&call_log)));
        let stt = Arc::new(FakeStt::new(Arc::clone(&call_log)));
        let (rt, _events) = DesktopVoiceRuntime::with_stt(Arc::new(tts), stt);

        let epoch_before_stop = rt.stt_cancel_epoch();
        rt.stop_listening(true);
        call_log.lock().unwrap_or_else(|e| e.into_inner()).clear();
        assert_eq!(
            rt.start_listening_if_epoch(VoiceLang::ViVn, epoch_before_stop)
                .unwrap(),
            None
        );
        assert!(
            call_log
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty()
        );

        let epoch_before_enqueue = rt.stt_cancel_epoch();
        rt.enqueue(req("e1", "tts wins", SpeechPriority::High));
        assert_eq!(
            spoken_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            "tts wins"
        );
        call_log.lock().unwrap_or_else(|e| e.into_inner()).clear();
        assert_eq!(
            rt.start_listening_if_epoch(VoiceLang::EnUs, epoch_before_enqueue)
                .unwrap(),
            None
        );
        assert!(
            call_log
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty()
        );

        let current_epoch = rt.stt_cancel_epoch();
        assert_eq!(
            rt.start_listening_if_epoch(VoiceLang::EnUs, current_epoch)
                .unwrap(),
            Some(1)
        );
        assert_eq!(
            *call_log.lock().unwrap_or_else(|e| e.into_inner()),
            vec!["tts:stop", "stt:start:1:en-US"]
        );
    }
}
