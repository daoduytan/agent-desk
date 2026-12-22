use std::collections::HashMap;
use std::fmt;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, RwLock, mpsc};
use std::thread;
use std::time::Duration;

use crate::models::{EditorInfo, EditorsSnapshot};

const DEFAULT_LAUNCH_GRACE_WAIT: Duration = Duration::from_millis(1200);
const MAX_STDERR_CAPTURE_BYTES: usize = 4096;

/// Errors returned by local editor detection and launch operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditorError {
    NotFound(String),
    LaunchFailed(String),
}

impl fmt::Display for EditorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(id) => write!(f, "editor not found: {id}"),
            Self::LaunchFailed(msg) => write!(f, "failed to launch editor: {msg}"),
        }
    }
}

impl std::error::Error for EditorError {}

/// Executable invocation built for opening a project, file, or folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchCommand {
    pub program: String,
    pub args: Vec<String>,
}

/// Filesystem kind returned by [`EditorEnv::stat_kind`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditorFileKind {
    Missing,
    File,
    Dir,
}

/// Environment abstraction for deterministic cross-OS detection and launch tests.
pub trait EditorEnv: Send + Sync {
    fn os_name(&self) -> &str;
    fn home_dir(&self) -> Option<PathBuf>;
    fn look_path(&self, name: &str) -> Option<PathBuf>;
    fn stat_kind(&self, path: &Path) -> EditorFileKind;
    fn launch(&self, cmd: &LaunchCommand) -> Result<(), String>;
}

/// Production host environment inspecting `PATH`, macOS app bundles, and spawning detached apps.
#[derive(Debug, Default)]
pub struct HostEditorEnv;

impl EditorEnv for HostEditorEnv {
    fn os_name(&self) -> &str {
        std::env::consts::OS
    }

    fn home_dir(&self) -> Option<PathBuf> {
        std::env::var_os("HOME").map(PathBuf::from)
    }

    fn look_path(&self, name: &str) -> Option<PathBuf> {
        let trimmed = name.trim();
        if trimmed.is_empty() || trimmed.contains('/') {
            return None;
        }
        let mut search_dirs = Vec::new();
        if let Some(path_var) = std::env::var_os("PATH") {
            search_dirs.extend(std::env::split_paths(&path_var));
        }
        search_dirs.push(PathBuf::from("/opt/homebrew/bin"));
        search_dirs.push(PathBuf::from("/usr/local/bin"));
        if let Some(home) = self.home_dir() {
            search_dirs.push(home.join(".local/bin"));
        }
        search_dirs.push(PathBuf::from("/usr/bin"));

        for dir in search_dirs {
            let candidate = dir.join(trimmed);
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
        None
    }

    fn stat_kind(&self, path: &Path) -> EditorFileKind {
        match std::fs::metadata(path) {
            Ok(meta) if meta.is_dir() => EditorFileKind::Dir,
            Ok(_) => EditorFileKind::File,
            Err(_) => EditorFileKind::Missing,
        }
    }

    fn launch(&self, cmd: &LaunchCommand) -> Result<(), String> {
        let program = cmd.program.trim();
        if program.is_empty() {
            return Err("empty command name".to_string());
        }

        let mut child = Command::new(program)
            .args(&cmd.args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| err.to_string())?;

        let stderr_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
        let stderr_reader = child.stderr.take().map(|mut stderr| {
            let buf = Arc::clone(&stderr_buf);
            thread::spawn(move || {
                let mut chunk = [0u8; 512];
                loop {
                    match stderr.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            let mut guard = buf.lock().unwrap_or_else(|p| p.into_inner());
                            if guard.len() < MAX_STDERR_CAPTURE_BYTES {
                                let remaining =
                                    MAX_STDERR_CAPTURE_BYTES.saturating_sub(guard.len());
                                guard.extend_from_slice(&chunk[..n.min(remaining)]);
                            }
                        }
                    }
                }
            })
        });

        let (tx, rx) = mpsc::channel::<Result<ExitStatus, String>>();
        thread::spawn(move || {
            let result = child.wait().map_err(|err| err.to_string());
            let _ = tx.send(result);
        });

        match rx.recv_timeout(DEFAULT_LAUNCH_GRACE_WAIT) {
            Ok(Ok(status)) => {
                if let Some(handle) = stderr_reader {
                    let _ = handle.join();
                }
                if status.success() {
                    Ok(())
                } else {
                    let guard = stderr_buf.lock().unwrap_or_else(|p| p.into_inner());
                    let msg = String::from_utf8_lossy(&guard).trim().to_string();
                    if msg.is_empty() {
                        Err(format!("exited with {status}"))
                    } else {
                        Err(msg)
                    }
                }
            }
            Ok(Err(err)) => Err(err),
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(()),
            Err(mpsc::RecvTimeoutError::Disconnected) => Ok(()),
        }
    }
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LineArgStyle {
    Goto,
    Colon,
    Flag,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LaunchKind {
    Cli,
    MacOsOpen,
}

#[derive(Debug, Clone, Copy)]
struct EditorSpec {
    id: &'static str,
    name: &'static str,
    cli_names: &'static [&'static str],
    macos_embedded_clis: &'static [&'static str],
    macos_apps: &'static [&'static str],
    line_style: LineArgStyle,
    dir_via_macos_open: bool,
}

#[derive(Debug, Clone)]
struct DetectedEditor {
    info: EditorInfo,
    spec: EditorSpec,
    launch_kind: LaunchKind,
    binary_path: String,
    app_path: String,
}

const EDITOR_CATALOG: &[EditorSpec] = &[
    EditorSpec {
        id: "cursor",
        name: "Cursor",
        cli_names: &["cursor"],
        macos_embedded_clis: &["Contents/Resources/app/bin/cursor"],
        macos_apps: &["Cursor.app"],
        line_style: LineArgStyle::Goto,
        dir_via_macos_open: false,
    },
    EditorSpec {
        id: "vscode",
        name: "VS Code",
        cli_names: &["code"],
        macos_embedded_clis: &["Contents/Resources/app/bin/code"],
        macos_apps: &["Visual Studio Code.app"],
        line_style: LineArgStyle::Goto,
        dir_via_macos_open: false,
    },
    EditorSpec {
        id: "antigravity",
        name: "Antigravity",
        // Do not probe bare `agy` on PATH: standalone `~/.local/bin/agy` is the
        // Antigravity CLI agent, not a VS Code-style GUI launcher.
        cli_names: &["antigravity"],
        macos_embedded_clis: &[
            "Contents/Resources/app/bin/agy",
            "Contents/Resources/app/bin/antigravity",
        ],
        macos_apps: &["Antigravity.app"],
        line_style: LineArgStyle::Goto,
        dir_via_macos_open: false,
    },
    EditorSpec {
        id: "zed",
        name: "Zed",
        cli_names: &["zed"],
        macos_embedded_clis: &["Contents/MacOS/cli"],
        macos_apps: &["Zed.app"],
        line_style: LineArgStyle::Colon,
        dir_via_macos_open: false,
    },
    EditorSpec {
        id: "windsurf",
        name: "Windsurf",
        cli_names: &["windsurf"],
        macos_embedded_clis: &["Contents/Resources/app/bin/windsurf"],
        macos_apps: &["Windsurf.app"],
        line_style: LineArgStyle::Goto,
        dir_via_macos_open: false,
    },
    EditorSpec {
        id: "vscode-insiders",
        name: "VS Code Insiders",
        cli_names: &["code-insiders"],
        macos_embedded_clis: &["Contents/Resources/app/bin/code-insiders"],
        macos_apps: &["Visual Studio Code - Insiders.app"],
        line_style: LineArgStyle::Goto,
        dir_via_macos_open: false,
    },
    EditorSpec {
        id: "sublime",
        name: "Sublime Text",
        cli_names: &["subl"],
        macos_embedded_clis: &["Contents/SharedSupport/bin/subl"],
        macos_apps: &["Sublime Text.app"],
        line_style: LineArgStyle::Colon,
        dir_via_macos_open: false,
    },
    EditorSpec {
        id: "webstorm",
        name: "WebStorm",
        cli_names: &["webstorm"],
        macos_embedded_clis: &["Contents/MacOS/webstorm"],
        macos_apps: &["WebStorm.app"],
        line_style: LineArgStyle::Flag,
        dir_via_macos_open: false,
    },
    EditorSpec {
        id: "goland",
        name: "GoLand",
        cli_names: &["goland"],
        macos_embedded_clis: &["Contents/MacOS/goland"],
        macos_apps: &["GoLand.app"],
        line_style: LineArgStyle::Flag,
        dir_via_macos_open: false,
    },
    EditorSpec {
        id: "intellij",
        name: "IntelliJ IDEA",
        cli_names: &["idea"],
        macos_embedded_clis: &["Contents/MacOS/idea"],
        macos_apps: &["IntelliJ IDEA.app", "IntelliJ IDEA CE.app"],
        line_style: LineArgStyle::Flag,
        dir_via_macos_open: false,
    },
    EditorSpec {
        id: "pycharm",
        name: "PyCharm",
        cli_names: &["pycharm"],
        macos_embedded_clis: &["Contents/MacOS/pycharm"],
        macos_apps: &["PyCharm.app", "PyCharm CE.app"],
        line_style: LineArgStyle::Flag,
        dir_via_macos_open: false,
    },
    EditorSpec {
        id: "xcode",
        name: "Xcode",
        cli_names: &["xed"],
        macos_embedded_clis: &[],
        macos_apps: &["Xcode.app"],
        line_style: LineArgStyle::Flag,
        dir_via_macos_open: true,
    },
];

#[derive(Default)]
struct EditorCache {
    detected: Vec<EditorInfo>,
    by_id: HashMap<String, DetectedEditor>,
}

/// Caches detected local GUI editors and launches projects, files, or folders.
pub struct EditorManager {
    env: Arc<dyn EditorEnv>,
    cache: RwLock<EditorCache>,
}

impl EditorManager {
    /// Creates an editor manager backed by `env` and performs initial detection.
    pub fn new(env: Arc<dyn EditorEnv>) -> Self {
        let mgr = Self {
            env,
            cache: RwLock::new(EditorCache::default()),
        };
        let _ = mgr.refresh();
        mgr
    }

    /// Returns cached detected editors in priority order.
    pub fn list(&self) -> Vec<EditorInfo> {
        self.cache
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .detected
            .clone()
    }

    /// Re-probes the host environment and refreshes the cached editor list.
    pub fn refresh(&self) -> Vec<EditorInfo> {
        let records = detect_editors(self.env.as_ref());
        let infos: Vec<EditorInfo> = records.iter().map(|r| r.info.clone()).collect();
        let mut by_id = HashMap::with_capacity(records.len());
        for rec in records {
            by_id.insert(rec.info.id.clone(), rec);
        }

        let mut cache = self.cache.write().unwrap_or_else(|p| p.into_inner());
        cache.detected = infos.clone();
        cache.by_id = by_id;
        infos
    }

    /// Looks up a cached editor by ID.
    pub fn find(&self, editor_id: &str) -> Option<EditorInfo> {
        self.cache
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .by_id
            .get(editor_id.trim())
            .map(|r| r.info.clone())
    }

    /// Resolves the effective default editor ID, preferring `saved` if still installed.
    pub fn resolve_default_editor(&self, saved: Option<&str>) -> String {
        let cache = self.cache.read().unwrap_or_else(|p| p.into_inner());
        if cache.detected.is_empty() {
            return String::new();
        }
        if let Some(id) = saved.map(str::trim).filter(|s| !s.is_empty())
            && cache.detected.iter().any(|ed| ed.id == id)
        {
            return id.to_string();
        }
        cache.detected[0].id.clone()
    }

    /// Builds a host-local [`EditorsSnapshot`] using the optional persisted default ID.
    pub fn snapshot(&self, saved_default: Option<&str>) -> EditorsSnapshot {
        EditorsSnapshot {
            local_supported: true,
            default_editor: self.resolve_default_editor(saved_default),
            editors: self.list(),
        }
    }

    /// Launches `editor_id` targeting a project directory or file (with optional 1-based line).
    pub fn open(
        &self,
        editor_id: &str,
        target_path: &Path,
        is_dir: bool,
        line: Option<usize>,
    ) -> Result<EditorInfo, EditorError> {
        let rec = self
            .cache
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .by_id
            .get(editor_id.trim())
            .cloned()
            .ok_or_else(|| EditorError::NotFound(editor_id.to_string()))?;

        let target_str = target_path.to_string_lossy();
        let cmd = build_launch_command(&rec, &target_str, is_dir, line.unwrap_or(0));
        self.env.launch(&cmd).map_err(EditorError::LaunchFailed)?;
        Ok(rec.info)
    }

    /// Opens a directory in the OS file manager (`open` on macOS, `xdg-open` on Linux).
    pub fn open_folder(&self, target_path: &Path) -> Result<(), EditorError> {
        let target_str = target_path.to_string_lossy();
        let clean = target_str.trim();
        if clean.is_empty() {
            return Err(EditorError::LaunchFailed("empty folder path".to_string()));
        }
        let bin = match self.env.os_name() {
            "macos" | "darwin" => "open",
            "windows" => "explorer",
            _ => "xdg-open",
        };
        let program = self
            .env
            .look_path(bin)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| bin.to_string());
        let cmd = LaunchCommand {
            program,
            args: vec![clean.to_string()],
        };
        self.env.launch(&cmd).map_err(EditorError::LaunchFailed)
    }
}

fn detect_editors(env: &dyn EditorEnv) -> Vec<DetectedEditor> {
    let os = env.os_name().to_ascii_lowercase();
    let is_macos = os == "macos" || os == "darwin";
    let home = env.home_dir();

    let mut out = Vec::new();
    for &spec in EDITOR_CATALOG {
        if let Some(rec) = detect_one_editor(env, is_macos, home.as_deref(), spec) {
            out.push(rec);
        }
    }
    out
}

fn detect_one_editor(
    env: &dyn EditorEnv,
    is_macos: bool,
    home: Option<&Path>,
    spec: EditorSpec,
) -> Option<DetectedEditor> {
    for &cli_name in spec.cli_names {
        if let Some(bin_path) = env.look_path(cli_name) {
            let app_path = if spec.dir_via_macos_open {
                if is_macos {
                    let bundle = find_macos_app_bundle(env, home, spec.macos_apps)?;
                    bundle.to_string_lossy().into_owned()
                } else {
                    spec.macos_apps
                        .first()
                        .map(|n| n.strip_suffix(".app").unwrap_or(n).to_string())
                        .unwrap_or_else(|| spec.name.to_string())
                }
            } else {
                String::new()
            };
            return Some(DetectedEditor {
                info: EditorInfo {
                    id: spec.id.to_string(),
                    name: spec.name.to_string(),
                    supports_line_jump: true,
                },
                spec,
                launch_kind: LaunchKind::Cli,
                binary_path: bin_path.to_string_lossy().into_owned(),
                app_path,
            });
        }
    }

    if !is_macos {
        return None;
    }

    let bundles = macos_app_bundle_candidates(home, spec.macos_apps);
    for bundle in &bundles {
        for &rel_cli in spec.macos_embedded_clis {
            let cli_path = bundle.join(rel_cli);
            if env.stat_kind(&cli_path) == EditorFileKind::File {
                return Some(DetectedEditor {
                    info: EditorInfo {
                        id: spec.id.to_string(),
                        name: spec.name.to_string(),
                        supports_line_jump: true,
                    },
                    spec,
                    launch_kind: LaunchKind::Cli,
                    binary_path: cli_path.to_string_lossy().into_owned(),
                    app_path: bundle.to_string_lossy().into_owned(),
                });
            }
        }
    }

    for bundle in bundles {
        if env.stat_kind(&bundle) == EditorFileKind::Dir {
            return Some(DetectedEditor {
                info: EditorInfo {
                    id: spec.id.to_string(),
                    name: spec.name.to_string(),
                    supports_line_jump: false,
                },
                spec,
                launch_kind: LaunchKind::MacOsOpen,
                binary_path: String::new(),
                app_path: bundle.to_string_lossy().into_owned(),
            });
        }
    }

    None
}

fn macos_app_bundle_candidates(home: Option<&Path>, app_names: &[&str]) -> Vec<PathBuf> {
    let mut out = Vec::with_capacity(app_names.len().saturating_mul(2));
    for &app_name in app_names {
        out.push(PathBuf::from("/Applications").join(app_name));
        if let Some(home_dir) = home {
            out.push(home_dir.join("Applications").join(app_name));
        }
    }
    out
}

fn find_macos_app_bundle(
    env: &dyn EditorEnv,
    home: Option<&Path>,
    app_names: &[&str],
) -> Option<PathBuf> {
    macos_app_bundle_candidates(home, app_names)
        .into_iter()
        .find(|bundle| env.stat_kind(bundle) == EditorFileKind::Dir)
}

fn build_launch_command(
    rec: &DetectedEditor,
    target_path: &str,
    is_dir: bool,
    line: usize,
) -> LaunchCommand {
    if rec.launch_kind == LaunchKind::MacOsOpen || (is_dir && rec.spec.dir_via_macos_open) {
        let app_target = if !rec.app_path.is_empty() {
            rec.app_path.clone()
        } else {
            rec.spec
                .macos_apps
                .first()
                .map(|n| n.strip_suffix(".app").unwrap_or(n).to_string())
                .unwrap_or_else(|| rec.spec.name.to_string())
        };
        return LaunchCommand {
            program: "open".to_string(),
            args: vec!["-a".to_string(), app_target, target_path.to_string()],
        };
    }

    if is_dir || line == 0 {
        return LaunchCommand {
            program: rec.binary_path.clone(),
            args: vec![target_path.to_string()],
        };
    }

    match rec.spec.line_style {
        LineArgStyle::Goto => LaunchCommand {
            program: rec.binary_path.clone(),
            args: vec!["--goto".to_string(), format!("{target_path}:{line}")],
        },
        LineArgStyle::Colon => LaunchCommand {
            program: rec.binary_path.clone(),
            args: vec![format!("{target_path}:{line}")],
        },
        LineArgStyle::Flag => LaunchCommand {
            program: rec.binary_path.clone(),
            args: vec![
                "--line".to_string(),
                line.to_string(),
                target_path.to_string(),
            ],
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::sync::Mutex;

    struct FakeEditorEnv {
        os: &'static str,
        home: Option<PathBuf>,
        bins: HashMap<String, PathBuf>,
        dirs: HashSet<PathBuf>,
        files: HashSet<PathBuf>,
        launched: Mutex<Vec<LaunchCommand>>,
        launch_error: Option<String>,
    }

    impl FakeEditorEnv {
        fn new(os: &'static str, home: &str) -> Self {
            Self {
                os,
                home: Some(PathBuf::from(home)),
                bins: HashMap::new(),
                dirs: HashSet::new(),
                files: HashSet::new(),
                launched: Mutex::new(Vec::new()),
                launch_error: None,
            }
        }
    }

    impl EditorEnv for FakeEditorEnv {
        fn os_name(&self) -> &str {
            self.os
        }

        fn home_dir(&self) -> Option<PathBuf> {
            self.home.clone()
        }

        fn look_path(&self, name: &str) -> Option<PathBuf> {
            self.bins.get(name).cloned()
        }

        fn stat_kind(&self, path: &Path) -> EditorFileKind {
            if self.dirs.contains(path) {
                EditorFileKind::Dir
            } else if self.files.contains(path) {
                EditorFileKind::File
            } else {
                EditorFileKind::Missing
            }
        }

        fn launch(&self, cmd: &LaunchCommand) -> Result<(), String> {
            self.launched.lock().unwrap().push(cmd.clone());
            if let Some(err) = &self.launch_error {
                return Err(err.clone());
            }
            Ok(())
        }
    }

    #[test]
    fn detects_cli_embedded_cli_bundle_fallback_and_xcode_requirement() {
        let mut env = FakeEditorEnv::new("macos", "/Users/dev");
        env.bins
            .insert("code".into(), PathBuf::from("/usr/local/bin/code"));
        env.bins.insert("xed".into(), PathBuf::from("/usr/bin/xed")); // no Xcode.app -> skipped
        env.files
            .insert(PathBuf::from("/Applications/Zed.app/Contents/MacOS/cli"));
        env.dirs
            .insert(PathBuf::from("/Users/dev/Applications/Cursor.app"));
        env.dirs.insert(PathBuf::from("/Applications/WebStorm.app"));
        env.files.insert(PathBuf::from(
            "/Applications/WebStorm.app/Contents/MacOS/webstorm",
        ));

        let env = Arc::new(env);
        let mgr = EditorManager::new(env.clone());
        let ids: Vec<String> = mgr.list().into_iter().map(|e| e.id).collect();
        assert_eq!(ids, vec!["cursor", "vscode", "zed", "webstorm"]);

        let cursor = mgr.find("cursor").unwrap();
        assert!(!cursor.supports_line_jump);
        assert!(mgr.find("vscode").unwrap().supports_line_jump);
        assert!(mgr.find("zed").unwrap().supports_line_jump);
        assert!(mgr.find("xcode").is_none());
        assert_eq!(mgr.resolve_default_editor(Some("zed")), "zed");
        assert_eq!(mgr.resolve_default_editor(Some("missing")), "cursor");

        mgr.open("vscode", Path::new("/tmp/app/main.rs"), false, Some(42))
            .unwrap();
        mgr.open("zed", Path::new("/tmp/app/main.rs"), false, Some(7))
            .unwrap();
        mgr.open("webstorm", Path::new("/tmp/app/main.rs"), false, Some(9))
            .unwrap();
        mgr.open("cursor", Path::new("/tmp/app"), true, None)
            .unwrap();
        mgr.open_folder(Path::new("/tmp/app")).unwrap();

        let cmds = env.launched.lock().unwrap().clone();
        assert_eq!(
            cmds[0],
            LaunchCommand {
                program: "/usr/local/bin/code".into(),
                args: vec!["--goto".into(), "/tmp/app/main.rs:42".into()],
            }
        );
        assert_eq!(
            cmds[1],
            LaunchCommand {
                program: "/Applications/Zed.app/Contents/MacOS/cli".into(),
                args: vec!["/tmp/app/main.rs:7".into()],
            }
        );
        assert_eq!(
            cmds[2],
            LaunchCommand {
                program: "/Applications/WebStorm.app/Contents/MacOS/webstorm".into(),
                args: vec!["--line".into(), "9".into(), "/tmp/app/main.rs".into()],
            }
        );
        assert_eq!(
            cmds[3],
            LaunchCommand {
                program: "open".into(),
                args: vec![
                    "-a".into(),
                    "/Users/dev/Applications/Cursor.app".into(),
                    "/tmp/app".into()
                ],
            }
        );
        assert_eq!(
            cmds[4],
            LaunchCommand {
                program: "open".into(),
                args: vec!["/tmp/app".into()],
            }
        );
    }

    #[test]
    fn xcode_dir_uses_macos_open_and_launch_errors_propagate() {
        let mut env = FakeEditorEnv::new("macos", "/Users/dev");
        env.bins.insert("xed".into(), PathBuf::from("/usr/bin/xed"));
        env.dirs.insert(PathBuf::from("/Applications/Xcode.app"));
        env.launch_error = None;
        let env = Arc::new(env);
        let mgr = EditorManager::new(env.clone());
        assert!(mgr.find("xcode").is_some());
        mgr.open("xcode", Path::new("/tmp/ios"), true, None)
            .unwrap();
        mgr.open("xcode", Path::new("/tmp/ios/App.swift"), false, Some(15))
            .unwrap();
        let cmds = env.launched.lock().unwrap().clone();
        assert_eq!(
            cmds[0],
            LaunchCommand {
                program: "open".into(),
                args: vec![
                    "-a".into(),
                    "/Applications/Xcode.app".into(),
                    "/tmp/ios".into()
                ],
            }
        );
        assert_eq!(
            cmds[1],
            LaunchCommand {
                program: "/usr/bin/xed".into(),
                args: vec!["--line".into(), "15".into(), "/tmp/ios/App.swift".into()],
            }
        );

        let mut fail_env = FakeEditorEnv::new("linux", "/home/dev");
        fail_env
            .bins
            .insert("code".into(), PathBuf::from("/usr/bin/code"));
        fail_env.launch_error = Some("spawn boom".into());
        let fail_mgr = EditorManager::new(Arc::new(fail_env));
        assert!(matches!(
            fail_mgr.open("missing", Path::new("/tmp/a"), true, None),
            Err(EditorError::NotFound(_))
        ));
        assert!(matches!(
            fail_mgr.open("vscode", Path::new("/tmp/a"), true, None),
            Err(EditorError::LaunchFailed(_))
        ));
    }

    #[test]
    fn antigravity_ignores_standalone_agy_cli_agent_and_uses_app_bundle_or_embedded_cli() {
        // Case 1: macOS with standalone `agy` CLI agent + Antigravity.app without embedded editor CLI.
        let mut mac_env = FakeEditorEnv::new("macos", "/Users/dev");
        mac_env
            .bins
            .insert("agy".into(), PathBuf::from("/Users/dev/.local/bin/agy"));
        mac_env
            .dirs
            .insert(PathBuf::from("/Applications/Antigravity.app"));

        let mac_env = Arc::new(mac_env);
        let mac_mgr = EditorManager::new(mac_env.clone());
        let ag = mac_mgr
            .find("antigravity")
            .expect("should detect app bundle");
        assert!(!ag.supports_line_jump);

        mac_mgr
            .open("antigravity", Path::new("/tmp/project"), true, None)
            .unwrap();
        mac_mgr
            .open(
                "antigravity",
                Path::new("/tmp/project/main.rs"),
                false,
                Some(12),
            )
            .unwrap();
        let cmds = mac_env.launched.lock().unwrap().clone();
        assert_eq!(
            cmds[0],
            LaunchCommand {
                program: "open".into(),
                args: vec![
                    "-a".into(),
                    "/Applications/Antigravity.app".into(),
                    "/tmp/project".into(),
                ],
            }
        );
        assert_eq!(
            cmds[1],
            LaunchCommand {
                program: "open".into(),
                args: vec![
                    "-a".into(),
                    "/Applications/Antigravity.app".into(),
                    "/tmp/project/main.rs".into(),
                ],
            }
        );

        // Case 2: macOS with embedded IDE CLI inside Antigravity.app still uses --goto.
        let mut ide_env = FakeEditorEnv::new("macos", "/Users/dev");
        ide_env
            .bins
            .insert("agy".into(), PathBuf::from("/Users/dev/.local/bin/agy"));
        ide_env
            .dirs
            .insert(PathBuf::from("/Applications/Antigravity.app"));
        ide_env.files.insert(PathBuf::from(
            "/Applications/Antigravity.app/Contents/Resources/app/bin/agy",
        ));

        let ide_env = Arc::new(ide_env);
        let ide_mgr = EditorManager::new(ide_env.clone());
        assert!(ide_mgr.find("antigravity").unwrap().supports_line_jump);
        ide_mgr
            .open(
                "antigravity",
                Path::new("/tmp/project/main.rs"),
                false,
                Some(12),
            )
            .unwrap();
        assert_eq!(
            ide_env.launched.lock().unwrap()[0],
            LaunchCommand {
                program: "/Applications/Antigravity.app/Contents/Resources/app/bin/agy".into(),
                args: vec!["--goto".into(), "/tmp/project/main.rs:12".into()],
            }
        );

        // Case 3: Linux with standalone `agy` CLI agent only does not falsely detect Antigravity.
        let mut linux_env = FakeEditorEnv::new("linux", "/home/dev");
        linux_env
            .bins
            .insert("agy".into(), PathBuf::from("/home/dev/.local/bin/agy"));
        let linux_mgr = EditorManager::new(Arc::new(linux_env));
        assert!(linux_mgr.find("antigravity").is_none());
    }
}
