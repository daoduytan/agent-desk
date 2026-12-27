//! Embedded SVG icon set for the desktop UI.
//!
//! Icons are ported from `../agent-manager/web/src/components/Icon.tsx`
//! (24×24, stroke 1.5, round caps/joins). GPUI 0.2.2 rasterizes SVGs into an
//! alpha mask tinted by `text_color`, so a single file serves every theme and
//! color.
//!
//! ## Attribution
//!
//! The icon geometry is derived from [Lucide](https://lucide.dev) and is used
//! under the ISC License
//! (<https://github.com/lucide-icons/lucide/blob/main/LICENSE>).

use std::borrow::Cow;

use agent_desk_core::models::AgentType;
use gpui::{
    AnyElement, AssetSource, IntoElement, ObjectFit, Pixels, Rgba, SharedString, Styled,
    StyledImage, Svg, img, svg,
};

/// Icon identifiers used by the Part 1 sidebar, settings modal, and project
/// icon grid. File names are kebab-case under `assets/icons/`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IconName {
    // Navigation / chrome
    Terminal,
    Settings,
    Search,
    MessageSquare,
    Activity,
    Clock,
    ChevronRight,
    ChevronDown,
    Plus,
    MoreHorizontal,
    Command,
    Sun,
    Moon,
    X,
    Check,
    // Tools
    Workflow,
    Blocks,
    GitPullRequest,
    // Project menu
    ExternalLink,
    FolderOpen,
    Layers,
    ShieldCheck,
    Trash,
    Tag,
    Image,
    // Lifecycle
    CircleDot,
    PauseCircle,
    CheckCircle,
    XCircle,
    // Project icon grid (PROJECT_ICON_ORDER)
    Folder,
    Code,
    Globe,
    Smartphone,
    Database,
    Server,
    Package,
    Bot,
    Cpu,
    Rocket,
    Zap,
    Layout,
    GitBranch,
    Book,
    // Settings modal
    Copy,
    Link,
    Bell,
    RefreshCw,
    AlertTriangle,
    Download,
    // Part 2 inbox / context menu
    PanelLeft,
    PanelLeftClose,
    PanelRight,
    PanelRightClose,
    Sliders,
    Pin,
    Pencil,
    Columns2,
    Rows2,
    Lock,
    ArrowRight,
    GitBranchPlus,
    // Part 3 chat / diff
    FileDiff,
    Eye,
    Square,
    Paperclip,
    ArrowLeft,
    // Part 4 composer / split
    ArrowUp,
    Maximize2,
    // Settings parity (Go)
    Mic,
    RotateCcw,
    Volume2,
    // Session status spinner
    StatusSpinner,
    // Composer stop button ring spinner
    StopRingSpinner,
    // Feature task progress
    ClipboardCheck,
}

impl IconName {
    pub const ALL: [Self; 74] = [
        Self::Terminal,
        Self::Settings,
        Self::Search,
        Self::MessageSquare,
        Self::Activity,
        Self::Clock,
        Self::ChevronRight,
        Self::ChevronDown,
        Self::Plus,
        Self::MoreHorizontal,
        Self::Command,
        Self::Sun,
        Self::Moon,
        Self::X,
        Self::Check,
        Self::Workflow,
        Self::Blocks,
        Self::GitPullRequest,
        Self::ExternalLink,
        Self::FolderOpen,
        Self::Layers,
        Self::ShieldCheck,
        Self::Trash,
        Self::Tag,
        Self::Image,
        Self::CircleDot,
        Self::PauseCircle,
        Self::CheckCircle,
        Self::XCircle,
        Self::Folder,
        Self::Code,
        Self::Globe,
        Self::Smartphone,
        Self::Database,
        Self::Server,
        Self::Package,
        Self::Bot,
        Self::Cpu,
        Self::Rocket,
        Self::Zap,
        Self::Layout,
        Self::GitBranch,
        Self::Book,
        Self::Copy,
        Self::Link,
        Self::Bell,
        Self::RefreshCw,
        Self::AlertTriangle,
        Self::Download,
        Self::PanelLeft,
        Self::PanelLeftClose,
        Self::PanelRight,
        Self::PanelRightClose,
        Self::Sliders,
        Self::Pin,
        Self::Pencil,
        Self::Columns2,
        Self::Rows2,
        Self::Lock,
        Self::ArrowRight,
        Self::GitBranchPlus,
        Self::FileDiff,
        Self::Eye,
        Self::Square,
        Self::Paperclip,
        Self::ArrowLeft,
        Self::ArrowUp,
        Self::Maximize2,
        Self::Mic,
        Self::RotateCcw,
        Self::Volume2,
        Self::StatusSpinner,
        Self::StopRingSpinner,
        Self::ClipboardCheck,
    ];

    /// Asset path looked up by [`AgentDeskAssets`], e.g. `"icons/terminal.svg"`.
    pub fn asset_path(self) -> &'static str {
        match self {
            Self::Terminal => "icons/terminal.svg",
            Self::Settings => "icons/settings.svg",
            Self::Search => "icons/search.svg",
            Self::MessageSquare => "icons/message-square.svg",
            Self::Activity => "icons/activity.svg",
            Self::Clock => "icons/clock.svg",
            Self::ChevronRight => "icons/chevron-right.svg",
            Self::ChevronDown => "icons/chevron-down.svg",
            Self::Plus => "icons/plus.svg",
            Self::MoreHorizontal => "icons/more-horizontal.svg",
            Self::Command => "icons/command.svg",
            Self::Sun => "icons/sun.svg",
            Self::Moon => "icons/moon.svg",
            Self::X => "icons/x.svg",
            Self::Check => "icons/check.svg",
            Self::Workflow => "icons/workflow.svg",
            Self::Blocks => "icons/blocks.svg",
            Self::GitPullRequest => "icons/git-pull-request.svg",
            Self::ExternalLink => "icons/external-link.svg",
            Self::FolderOpen => "icons/folder-open.svg",
            Self::Layers => "icons/layers.svg",
            Self::ShieldCheck => "icons/shield-check.svg",
            Self::Trash => "icons/trash.svg",
            Self::Tag => "icons/tag.svg",
            Self::Image => "icons/image.svg",
            Self::CircleDot => "icons/circle-dot.svg",
            Self::PauseCircle => "icons/pause-circle.svg",
            Self::CheckCircle => "icons/check-circle.svg",
            Self::XCircle => "icons/x-circle.svg",
            Self::Folder => "icons/folder.svg",
            Self::Code => "icons/code.svg",
            Self::Globe => "icons/globe.svg",
            Self::Smartphone => "icons/smartphone.svg",
            Self::Database => "icons/database.svg",
            Self::Server => "icons/server.svg",
            Self::Package => "icons/package.svg",
            Self::Bot => "icons/bot.svg",
            Self::Cpu => "icons/cpu.svg",
            Self::Rocket => "icons/rocket.svg",
            Self::Zap => "icons/zap.svg",
            Self::Layout => "icons/layout.svg",
            Self::GitBranch => "icons/git-branch.svg",
            Self::Book => "icons/book.svg",
            Self::Copy => "icons/copy.svg",
            Self::Link => "icons/link.svg",
            Self::Bell => "icons/bell.svg",
            Self::RefreshCw => "icons/refresh-cw.svg",
            Self::AlertTriangle => "icons/alert-triangle.svg",
            Self::Download => "icons/download.svg",
            Self::PanelLeft => "icons/panel-left.svg",
            Self::PanelLeftClose => "icons/panel-left-close.svg",
            Self::PanelRight => "icons/panel-right.svg",
            Self::PanelRightClose => "icons/panel-right-close.svg",
            Self::Sliders => "icons/sliders.svg",
            Self::Pin => "icons/pin.svg",
            Self::Pencil => "icons/pencil.svg",
            Self::Columns2 => "icons/columns-2.svg",
            Self::Rows2 => "icons/rows-2.svg",
            Self::Lock => "icons/lock.svg",
            Self::ArrowRight => "icons/arrow-right.svg",
            Self::GitBranchPlus => "icons/git-branch-plus.svg",
            Self::FileDiff => "icons/file-diff.svg",
            Self::Eye => "icons/eye.svg",
            Self::Square => "icons/square.svg",
            Self::Paperclip => "icons/paperclip.svg",
            Self::ArrowLeft => "icons/arrow-left.svg",
            Self::ArrowUp => "icons/arrow-up.svg",
            Self::Maximize2 => "icons/maximize-2.svg",
            Self::Mic => "icons/mic.svg",
            Self::RotateCcw => "icons/rotate-ccw.svg",
            Self::Volume2 => "icons/volume-2.svg",
            Self::StatusSpinner => "icons/status-spinner.svg",
            Self::StopRingSpinner => "icons/stop-ring-spinner.svg",
            Self::ClipboardCheck => "icons/clipboard-check.svg",
        }
    }

    /// File name relative to the `icons/` asset directory.
    fn file_name(self) -> &'static str {
        self.asset_path().trim_start_matches("icons/")
    }
}

fn icon_bytes(name: IconName) -> &'static [u8] {
    match name {
        IconName::Terminal => include_bytes!("../assets/icons/terminal.svg"),
        IconName::Settings => include_bytes!("../assets/icons/settings.svg"),
        IconName::Search => include_bytes!("../assets/icons/search.svg"),
        IconName::MessageSquare => include_bytes!("../assets/icons/message-square.svg"),
        IconName::Activity => include_bytes!("../assets/icons/activity.svg"),
        IconName::Clock => include_bytes!("../assets/icons/clock.svg"),
        IconName::ChevronRight => include_bytes!("../assets/icons/chevron-right.svg"),
        IconName::ChevronDown => include_bytes!("../assets/icons/chevron-down.svg"),
        IconName::Plus => include_bytes!("../assets/icons/plus.svg"),
        IconName::MoreHorizontal => include_bytes!("../assets/icons/more-horizontal.svg"),
        IconName::Command => include_bytes!("../assets/icons/command.svg"),
        IconName::Sun => include_bytes!("../assets/icons/sun.svg"),
        IconName::Moon => include_bytes!("../assets/icons/moon.svg"),
        IconName::X => include_bytes!("../assets/icons/x.svg"),
        IconName::Check => include_bytes!("../assets/icons/check.svg"),
        IconName::Workflow => include_bytes!("../assets/icons/workflow.svg"),
        IconName::Blocks => include_bytes!("../assets/icons/blocks.svg"),
        IconName::GitPullRequest => include_bytes!("../assets/icons/git-pull-request.svg"),
        IconName::ExternalLink => include_bytes!("../assets/icons/external-link.svg"),
        IconName::FolderOpen => include_bytes!("../assets/icons/folder-open.svg"),
        IconName::Layers => include_bytes!("../assets/icons/layers.svg"),
        IconName::ShieldCheck => include_bytes!("../assets/icons/shield-check.svg"),
        IconName::Trash => include_bytes!("../assets/icons/trash.svg"),
        IconName::Tag => include_bytes!("../assets/icons/tag.svg"),
        IconName::Image => include_bytes!("../assets/icons/image.svg"),
        IconName::CircleDot => include_bytes!("../assets/icons/circle-dot.svg"),
        IconName::PauseCircle => include_bytes!("../assets/icons/pause-circle.svg"),
        IconName::CheckCircle => include_bytes!("../assets/icons/check-circle.svg"),
        IconName::XCircle => include_bytes!("../assets/icons/x-circle.svg"),
        IconName::Folder => include_bytes!("../assets/icons/folder.svg"),
        IconName::Code => include_bytes!("../assets/icons/code.svg"),
        IconName::Globe => include_bytes!("../assets/icons/globe.svg"),
        IconName::Smartphone => include_bytes!("../assets/icons/smartphone.svg"),
        IconName::Database => include_bytes!("../assets/icons/database.svg"),
        IconName::Server => include_bytes!("../assets/icons/server.svg"),
        IconName::Package => include_bytes!("../assets/icons/package.svg"),
        IconName::Bot => include_bytes!("../assets/icons/bot.svg"),
        IconName::Cpu => include_bytes!("../assets/icons/cpu.svg"),
        IconName::Rocket => include_bytes!("../assets/icons/rocket.svg"),
        IconName::Zap => include_bytes!("../assets/icons/zap.svg"),
        IconName::Layout => include_bytes!("../assets/icons/layout.svg"),
        IconName::GitBranch => include_bytes!("../assets/icons/git-branch.svg"),
        IconName::Book => include_bytes!("../assets/icons/book.svg"),
        IconName::Copy => include_bytes!("../assets/icons/copy.svg"),
        IconName::Link => include_bytes!("../assets/icons/link.svg"),
        IconName::Bell => include_bytes!("../assets/icons/bell.svg"),
        IconName::RefreshCw => include_bytes!("../assets/icons/refresh-cw.svg"),
        IconName::AlertTriangle => include_bytes!("../assets/icons/alert-triangle.svg"),
        IconName::Download => include_bytes!("../assets/icons/download.svg"),
        IconName::PanelLeft => include_bytes!("../assets/icons/panel-left.svg"),
        IconName::PanelLeftClose => include_bytes!("../assets/icons/panel-left-close.svg"),
        IconName::PanelRight => include_bytes!("../assets/icons/panel-right.svg"),
        IconName::PanelRightClose => include_bytes!("../assets/icons/panel-right-close.svg"),
        IconName::Sliders => include_bytes!("../assets/icons/sliders.svg"),
        IconName::Pin => include_bytes!("../assets/icons/pin.svg"),
        IconName::Pencil => include_bytes!("../assets/icons/pencil.svg"),
        IconName::Columns2 => include_bytes!("../assets/icons/columns-2.svg"),
        IconName::Rows2 => include_bytes!("../assets/icons/rows-2.svg"),
        IconName::Lock => include_bytes!("../assets/icons/lock.svg"),
        IconName::ArrowRight => include_bytes!("../assets/icons/arrow-right.svg"),
        IconName::GitBranchPlus => include_bytes!("../assets/icons/git-branch-plus.svg"),
        IconName::FileDiff => include_bytes!("../assets/icons/file-diff.svg"),
        IconName::Eye => include_bytes!("../assets/icons/eye.svg"),
        IconName::Square => include_bytes!("../assets/icons/square.svg"),
        IconName::Paperclip => include_bytes!("../assets/icons/paperclip.svg"),
        IconName::ArrowLeft => include_bytes!("../assets/icons/arrow-left.svg"),
        IconName::ArrowUp => include_bytes!("../assets/icons/arrow-up.svg"),
        IconName::Maximize2 => include_bytes!("../assets/icons/maximize-2.svg"),
        IconName::Mic => include_bytes!("../assets/icons/mic.svg"),
        IconName::RotateCcw => include_bytes!("../assets/icons/rotate-ccw.svg"),
        IconName::Volume2 => include_bytes!("../assets/icons/volume-2.svg"),
        IconName::StatusSpinner => include_bytes!("../assets/icons/status-spinner.svg"),
        IconName::StopRingSpinner => include_bytes!("../assets/icons/stop-ring-spinner.svg"),
        IconName::ClipboardCheck => include_bytes!("../assets/icons/clipboard-check.svg"),
    }
}

fn agent_logo_bytes(file_name: &str) -> Option<&'static [u8]> {
    match file_name {
        "antigravity-color.webp" => Some(include_bytes!(
            "../assets/agent-logo/antigravity-color.webp"
        )),
        "codex-color.webp" => Some(include_bytes!("../assets/agent-logo/codex-color.webp")),
        "cline.svg" => Some(include_bytes!("../assets/agent-logo/cline.svg")),
        "opencode.svg" => Some(include_bytes!("../assets/agent-logo/opencode.svg")),
        "grok.svg" => Some(include_bytes!("../assets/agent-logo/grok.svg")),
        "devin.svg" => Some(include_bytes!("../assets/agent-logo/devin.svg")),
        _ => None,
    }
}

const ALL_AGENT_LOGO_FILES: [&str; 6] = [
    "antigravity-color.webp",
    "codex-color.webp",
    "cline.svg",
    "opencode.svg",
    "grok.svg",
    "devin.svg",
];

/// Returns the embedded logo asset path for a coding agent (`agent-logo/...`),
/// or `None` when the agent uses the generic terminal fallback icon.
pub fn agent_logo_asset_path(agent: &AgentType) -> Option<&'static str> {
    match agent {
        AgentType::Antigravity => Some("agent-logo/antigravity-color.webp"),
        AgentType::Codex => Some("agent-logo/codex-color.webp"),
        AgentType::Cline => Some("agent-logo/cline.svg"),
        AgentType::OpenCode => Some("agent-logo/opencode.svg"),
        AgentType::Cursor => Some("agent-logo/grok.svg"),
        AgentType::Devin => Some("agent-logo/devin.svg"),
        _ => None,
    }
}

/// Renders the coding agent logo (full-color WebP for Antigravity/Codex,
/// theme-tinted SVG for Cline/OpenCode/Grok Build/Devin).
pub fn agent_logo(agent: &AgentType, mono_color: Rgba, size: Pixels) -> AnyElement {
    match agent_logo_asset_path(agent) {
        Some(path) if path.ends_with(".webp") => img(path)
            .w(size)
            .h(size)
            .flex_shrink_0()
            .object_fit(ObjectFit::Contain)
            .into_any_element(),
        Some(path) => svg()
            .path(path)
            .w(size)
            .h(size)
            .flex_shrink_0()
            .text_color(mono_color)
            .into_any_element(),
        None => icon(IconName::Terminal, mono_color, size)
            .flex_shrink_0()
            .into_any_element(),
    }
}

/// [`gpui::AssetSource`] serving the embedded icon set and coding agent logos.
/// Register once via `Application::new().with_assets(AgentDeskAssets)`.
pub struct AgentDeskAssets;

impl AssetSource for AgentDeskAssets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        if let Some(rest) = path.strip_prefix("icons/")
            && let Some(name) = IconName::ALL.into_iter().find(|n| n.file_name() == rest)
        {
            return Ok(Some(Cow::Borrowed(icon_bytes(name))));
        }
        if let Some(rest) = path.strip_prefix("agent-logo/")
            && let Some(bytes) = agent_logo_bytes(rest)
        {
            return Ok(Some(Cow::Borrowed(bytes)));
        }
        Ok(None)
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<SharedString>> {
        if path == "icons" {
            Ok(IconName::ALL
                .into_iter()
                .map(|n| SharedString::from(n.file_name()))
                .collect())
        } else if path == "agent-logo" {
            Ok(ALL_AGENT_LOGO_FILES
                .into_iter()
                .map(SharedString::from)
                .collect())
        } else {
            Ok(Vec::new())
        }
    }
}

/// Renders an icon tinted with `color` at `size` px (square).
pub fn icon(name: IconName, color: Rgba, size: Pixels) -> Svg {
    svg()
        .path(name.asset_path())
        .w(size)
        .h(size)
        .text_color(color)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::AssetSource;

    #[test]
    fn agent_desk_assets_loads_every_icon_name_and_lists_them() {
        let assets = AgentDeskAssets;
        for name in IconName::ALL {
            let path = name.asset_path();
            let bytes = assets
                .load(path)
                .expect("load should not error")
                .unwrap_or_else(|| panic!("missing asset for {path}"));
            let text = std::str::from_utf8(&bytes).expect("svg is utf8");
            assert!(text.starts_with("<svg"), "{path} must start with <svg");
            assert!(
                text.contains("viewBox=\"0 0 24 24\""),
                "{path} must use 24x24 viewBox"
            );
        }
        let listed = assets.list("icons").expect("list icons");
        for name in IconName::ALL {
            let file = name.asset_path().trim_start_matches("icons/");
            assert!(
                listed.iter().any(|p| p.as_ref() == file),
                "list(\"icons\") missing {file}"
            );
        }
        assert!(assets.load("icons/nope.svg").expect("load").is_none());
        assert!(assets.load("other/x.svg").expect("load").is_none());
        assert!(assets.list("other").expect("list").is_empty());
    }

    #[test]
    fn part2_inbox_icons_present_and_loadable() {
        let assets = AgentDeskAssets;
        let required = [
            IconName::PanelLeft,
            IconName::PanelLeftClose,
            IconName::Sliders,
            IconName::Pin,
            IconName::Pencil,
            IconName::Columns2,
            IconName::Rows2,
            IconName::Lock,
            IconName::ArrowRight,
            IconName::GitBranchPlus,
        ];
        for name in required {
            assert!(IconName::ALL.contains(&name));
            let bytes = assets
                .load(name.asset_path())
                .expect("load")
                .expect("asset bytes");
            let svg = std::str::from_utf8(&bytes).expect("utf8");
            assert!(svg.contains("stroke=\"currentColor\""));
        }
    }

    #[test]
    fn part3_chat_diff_icons_present_and_loadable() {
        let assets = AgentDeskAssets;
        let required = [
            IconName::FileDiff,
            IconName::Eye,
            IconName::Square,
            IconName::Paperclip,
            IconName::ArrowLeft,
        ];
        for name in required {
            assert!(IconName::ALL.contains(&name));
            let bytes = assets
                .load(name.asset_path())
                .expect("load")
                .expect("asset bytes");
            let svg = std::str::from_utf8(&bytes).expect("utf8");
            assert!(svg.contains("stroke=\"currentColor\""));
        }
    }

    #[test]
    fn part4_composer_split_icons_present_and_loadable() {
        let assets = AgentDeskAssets;
        for name in [IconName::ArrowUp, IconName::Maximize2] {
            assert!(IconName::ALL.contains(&name));
            let bytes = assets
                .load(name.asset_path())
                .expect("load")
                .expect("asset bytes");
            let svg = std::str::from_utf8(&bytes).expect("utf8");
            assert!(svg.contains("stroke=\"currentColor\""));
        }
    }

    #[test]
    fn agent_logos_are_present_and_loadable() {
        let assets = AgentDeskAssets;
        let agents = [
            AgentType::Antigravity,
            AgentType::Codex,
            AgentType::Cline,
            AgentType::OpenCode,
            AgentType::Cursor,
            AgentType::Devin,
        ];
        for agent in agents {
            let path = agent_logo_asset_path(&agent).expect("logo path");
            let bytes = assets
                .load(path)
                .expect("load ok")
                .unwrap_or_else(|| panic!("missing logo {path}"));
            assert!(!bytes.is_empty(), "{path} empty");
            if path.ends_with(".svg") {
                let text = std::str::from_utf8(&bytes).expect("svg utf8");
                assert!(
                    text.contains("currentColor"),
                    "{path} must use currentColor"
                );
            }
        }
    }

    #[test]
    fn status_spinner_icon_is_present_and_has_track_and_arc() {
        let assets = AgentDeskAssets;
        assert!(IconName::ALL.contains(&IconName::StatusSpinner));
        let bytes = assets
            .load(IconName::StatusSpinner.asset_path())
            .expect("load")
            .expect("status-spinner.svg bytes");
        let svg = std::str::from_utf8(&bytes).expect("utf8");
        assert!(svg.contains("viewBox=\"0 0 24 24\""));
        assert!(svg.contains("stroke=\"currentColor\""));
        assert!(svg.contains("stroke-opacity=\"0.2\""));
        assert!(svg.contains("<circle"));
        assert!(svg.contains("<path"));
    }

    #[test]
    fn stop_ring_spinner_icon_is_present_and_uses_current_color() {
        let assets = AgentDeskAssets;
        assert!(IconName::ALL.contains(&IconName::StopRingSpinner));
        let bytes = assets
            .load(IconName::StopRingSpinner.asset_path())
            .expect("load")
            .expect("stop-ring-spinner.svg bytes");
        let svg = std::str::from_utf8(&bytes).expect("utf8");
        assert!(svg.contains("viewBox=\"0 0 24 24\""));
        assert!(svg.contains("stroke=\"currentColor\""));
        assert!(svg.contains("<path"));
    }

    #[test]
    fn icon_names_are_unique_and_kebab_case() {
        let mut seen = std::collections::HashSet::new();
        for name in IconName::ALL {
            assert!(seen.insert(name.asset_path()), "duplicate {name:?}");
            let file = name.asset_path().trim_start_matches("icons/");
            assert!(file.ends_with(".svg"));
            assert!(
                file.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '.'),
                "{file} must be kebab-case"
            );
        }
    }
}
