//! Design tokens, curated color palettes, and theme persistence.
//!
//! Port of `../agent-manager/web/src/themes.css` + `styles.css` `:root`
//! blocks: 8 color schemes × Dark/Light = 16 palettes, 62 tokens each.

mod palettes;

use agent_desk_core::settings_store::SettingsStore;
use gpui::Rgba;
use serde::{Deserialize, Serialize};

pub const THEME_SETTING_BUCKET: &str = "setting";
pub const THEME_SETTING_KEY: &str = "desktop_theme_v1";
const THEME_SCHEMA: u32 = 1;

/// Curated color scheme identifiers, ported from `lib/theme.ts` `COLOR_SCHEMES`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ColorSchemeId {
    #[default]
    Default,
    Gruvbox,
    Catppuccin,
    RosePine,
    TokyoNight,
    Nord,
    Everforest,
    Solarized,
}

impl ColorSchemeId {
    pub const ALL: [Self; 8] = [
        Self::Default,
        Self::Gruvbox,
        Self::Catppuccin,
        Self::RosePine,
        Self::TokyoNight,
        Self::Nord,
        Self::Everforest,
        Self::Solarized,
    ];

    /// Stable persisted identifier (`"rose-pine"`, `"tokyo-night"`, ...).
    pub fn as_id(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Gruvbox => "gruvbox",
            Self::Catppuccin => "catppuccin",
            Self::RosePine => "rose-pine",
            Self::TokyoNight => "tokyo-night",
            Self::Nord => "nord",
            Self::Everforest => "everforest",
            Self::Solarized => "solarized",
        }
    }

    /// Parses a persisted identifier; accepts surrounding whitespace and any case.
    pub fn from_id(raw: &str) -> Option<Self> {
        let normalized = raw.trim().to_lowercase();
        Self::ALL.into_iter().find(|s| s.as_id() == normalized)
    }

    /// Index into the palette table (must match `theme::palettes::PALETTES` order).
    pub(crate) fn index(self) -> usize {
        match self {
            Self::Default => 0,
            Self::Gruvbox => 1,
            Self::Catppuccin => 2,
            Self::RosePine => 3,
            Self::TokyoNight => 4,
            Self::Nord => 5,
            Self::Everforest => 6,
            Self::Solarized => 7,
        }
    }
}

/// Light/dark polarity. No `System` mode in Part 1 (spec Non-Goals).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemeMode {
    #[default]
    Dark,
    Light,
}

impl ThemeMode {
    pub(crate) fn index(self) -> usize {
        match self {
            Self::Dark => 0,
            Self::Light => 1,
        }
    }
}

/// Persisted theme selection: one of 8 schemes × Dark/Light.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ThemeSelection {
    pub scheme: ColorSchemeId,
    pub mode: ThemeMode,
}

impl ThemeSelection {
    pub fn toggle_mode(&mut self) {
        self.mode = match self.mode {
            ThemeMode::Dark => ThemeMode::Light,
            ThemeMode::Light => ThemeMode::Dark,
        };
    }

    pub fn set_scheme(&mut self, scheme: ColorSchemeId) {
        self.scheme = scheme;
    }
}

/// 62 color tokens grouped exactly like the Go CSS custom properties.
/// Field names are the CSS variable names in snake_case.
/// Part 1 only consumes a subset; the full table ships for Parts 2–5.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy)]
pub struct ThemeTokens {
    // Surfaces
    pub bg_deep: Rgba,
    pub bg_page: Rgba,
    pub bg_session_list: Rgba,
    pub bg_session_hover: Rgba,
    pub bg_session_detail: Rgba,
    pub bg_card: Rgba,
    pub bg_raised: Rgba,
    pub bg_hover: Rgba,
    // Borders
    pub border_hairline: Rgba,
    pub border_strong: Rgba,
    pub card_last_border: Rgba,
    pub focus_ring: Rgba,
    // Text
    pub text_primary: Rgba,
    pub text_secondary: Rgba,
    pub text_muted: Rgba,
    // Primary buttons / chips
    pub btn_primary_bg: Rgba,
    pub btn_primary_hover: Rgba,
    pub btn_primary_ink: Rgba,
    pub btn_primary_highlight: Rgba,
    pub chip_active_count: Rgba,
    // Accent
    pub accent_primary: Rgba,
    pub accent_amber: Rgba,
    pub accent_amber_ink: Rgba,
    pub accent_amber_surface: Rgba,
    pub accent_amber_hover: Rgba,
    pub accent_amber_border: Rgba,
    pub accent_amber_border_hover: Rgba,
    pub option_check_ink: Rgba,
    // Status positive
    pub status_positive: Rgba,
    pub status_positive_ink: Rgba,
    pub status_positive_surface: Rgba,
    pub status_positive_hover: Rgba,
    pub status_positive_border: Rgba,
    pub status_positive_border_hover: Rgba,
    // Status negative
    pub status_negative: Rgba,
    pub status_negative_ink: Rgba,
    pub status_negative_surface: Rgba,
    pub status_negative_border: Rgba,
    // Message user
    pub msg_user_bg: Rgba,
    pub msg_user_border: Rgba,
    pub msg_user_ink: Rgba,
    // Code / Link
    pub code_inline_ink: Rgba,
    pub link_ink: Rgba,
    pub link_underline: Rgba,
    // Diff
    pub diff_add_bg: Rgba,
    pub diff_add_gutter_bg: Rgba,
    pub diff_add_ink: Rgba,
    pub diff_del_bg: Rgba,
    pub diff_del_gutter_bg: Rgba,
    pub diff_del_ink: Rgba,
    pub diff_hunk_bg: Rgba,
    pub diff_hunk_ink: Rgba,
    pub diff_renamed_ink: Rgba,
    // Menu
    pub menu_bg: Rgba,
    pub menu_border: Rgba,
    pub menu_hover_bg: Rgba,
    pub menu_active_bg: Rgba,
    pub menu_divider: Rgba,
    // Lifecycle
    pub lifecycle_active_ink: Rgba,
    pub lifecycle_on_hold_ink: Rgba,
    pub lifecycle_complete_ink: Rgba,
    pub lifecycle_dropped_ink: Rgba,
}

/// Returns the static token table for a scheme/mode pair (no per-frame alloc).
pub fn palette(scheme: ColorSchemeId, mode: ThemeMode) -> &'static ThemeTokens {
    palettes::palette(scheme, mode)
}

/// Surface colors for the 3-column shell (Part 3: all columns follow the
/// active theme palette in both Dark and Light modes).
///
/// Unmigrated sub-surfaces inside Column 3 (Composer, Workflows, PRs,
/// Extensions, Split Panes) carry their own explicit dark wrapper until
/// Parts 4–5.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ContentSurfaces {
    /// Root background behind the whole column row.
    pub root_bg: Rgba,
    /// Inbox (Column 2) background.
    pub col2_bg: Rgba,
    /// Inbox right border (hairline between Columns 2 and 3).
    pub col2_border: Rgba,
    /// Chat (Column 3) wrapper background.
    pub col3_bg: Rgba,
}

/// Resolves the column content surfaces for a theme mode. `p` must be the
/// palette for the same mode (i.e. `palette(sel.scheme, sel.mode)`).
pub fn content_surfaces(_mode: ThemeMode, p: &'static ThemeTokens) -> ContentSurfaces {
    ContentSurfaces {
        root_bg: p.bg_deep,
        col2_bg: p.bg_session_list,
        col2_border: p.border_hairline,
        col3_bg: p.bg_session_detail,
    }
}

/// Semantic Dark/Light colors for session labels and project pills, ported from
/// `../agent-manager/web/src/styles.css` `.label-color-*` blocks.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LabelColorTokens {
    pub bg: Rgba,
    pub border: Rgba,
    pub ink: Rgba,
    pub dot: Rgba,
}

const fn rgba_u8(hex_rgb: u32, alpha: f32) -> Rgba {
    Rgba {
        r: ((hex_rgb >> 16) & 0xff) as f32 / 255.0,
        g: ((hex_rgb >> 8) & 0xff) as f32 / 255.0,
        b: (hex_rgb & 0xff) as f32 / 255.0,
        a: alpha,
    }
}

/// Returns Dark or Light tokens for one of the 8 label colors, falling back to
/// `"slate"` for empty or unrecognized values.
pub fn label_color_tokens(color: &str, mode: ThemeMode) -> LabelColorTokens {
    let key = color.trim().to_ascii_lowercase();
    match (key.as_str(), mode) {
        ("blue", ThemeMode::Dark) => LabelColorTokens {
            bg: rgba_u8(0x3b82f6, 0.16),
            border: rgba_u8(0x60a5fa, 0.42),
            ink: rgba_u8(0xbfdbfe, 1.0),
            dot: rgba_u8(0x60a5fa, 1.0),
        },
        ("red", ThemeMode::Dark) => LabelColorTokens {
            bg: rgba_u8(0xef4444, 0.16),
            border: rgba_u8(0xf87171, 0.44),
            ink: rgba_u8(0xfecaca, 1.0),
            dot: rgba_u8(0xf87171, 1.0),
        },
        ("purple", ThemeMode::Dark) => LabelColorTokens {
            bg: rgba_u8(0xa855f7, 0.16),
            border: rgba_u8(0xc084fc, 0.44),
            ink: rgba_u8(0xe9d5ff, 1.0),
            dot: rgba_u8(0xc084fc, 1.0),
        },
        ("amber", ThemeMode::Dark) => LabelColorTokens {
            bg: rgba_u8(0xf59e0b, 0.16),
            border: rgba_u8(0xfbbf24, 0.44),
            ink: rgba_u8(0xfde68a, 1.0),
            dot: rgba_u8(0xfbbf24, 1.0),
        },
        ("green", ThemeMode::Dark) => LabelColorTokens {
            bg: rgba_u8(0x22c55e, 0.16),
            border: rgba_u8(0x4ade80, 0.42),
            ink: rgba_u8(0xbbf7d0, 1.0),
            dot: rgba_u8(0x4ade80, 1.0),
        },
        ("teal", ThemeMode::Dark) => LabelColorTokens {
            bg: rgba_u8(0x14b8a6, 0.16),
            border: rgba_u8(0x2dd4bf, 0.42),
            ink: rgba_u8(0x99f6e4, 1.0),
            dot: rgba_u8(0x2dd4bf, 1.0),
        },
        ("pink", ThemeMode::Dark) => LabelColorTokens {
            bg: rgba_u8(0xec4899, 0.16),
            border: rgba_u8(0xf472b6, 0.44),
            ink: rgba_u8(0xfbcfe8, 1.0),
            dot: rgba_u8(0xf472b6, 1.0),
        },
        (_, ThemeMode::Dark) => LabelColorTokens {
            bg: rgba_u8(0x94a3b8, 0.16),
            border: rgba_u8(0x94a3b8, 0.38),
            ink: rgba_u8(0xe2e8f0, 1.0),
            dot: rgba_u8(0x94a3b8, 1.0),
        },
        ("blue", ThemeMode::Light) => LabelColorTokens {
            bg: rgba_u8(0xeff6ff, 1.0),
            border: rgba_u8(0x2563eb, 0.36),
            ink: rgba_u8(0x1d4ed8, 1.0),
            dot: rgba_u8(0x2563eb, 1.0),
        },
        ("red", ThemeMode::Light) => LabelColorTokens {
            bg: rgba_u8(0xfef2f2, 1.0),
            border: rgba_u8(0xdc2626, 0.36),
            ink: rgba_u8(0xb91c1c, 1.0),
            dot: rgba_u8(0xdc2626, 1.0),
        },
        ("purple", ThemeMode::Light) => LabelColorTokens {
            bg: rgba_u8(0xfaf5ff, 1.0),
            border: rgba_u8(0x9333ea, 0.36),
            ink: rgba_u8(0x7e22ce, 1.0),
            dot: rgba_u8(0x9333ea, 1.0),
        },
        ("amber", ThemeMode::Light) => LabelColorTokens {
            bg: rgba_u8(0xfffbeb, 1.0),
            border: rgba_u8(0xd97706, 0.40),
            ink: rgba_u8(0xb45309, 1.0),
            dot: rgba_u8(0xd97706, 1.0),
        },
        ("green", ThemeMode::Light) => LabelColorTokens {
            bg: rgba_u8(0xf0fdf4, 1.0),
            border: rgba_u8(0x16a34a, 0.36),
            ink: rgba_u8(0x15803d, 1.0),
            dot: rgba_u8(0x16a34a, 1.0),
        },
        ("teal", ThemeMode::Light) => LabelColorTokens {
            bg: rgba_u8(0xf0fdfa, 1.0),
            border: rgba_u8(0x0d9488, 0.36),
            ink: rgba_u8(0x0f766e, 1.0),
            dot: rgba_u8(0x0d9488, 1.0),
        },
        ("pink", ThemeMode::Light) => LabelColorTokens {
            bg: rgba_u8(0xfdf2f8, 1.0),
            border: rgba_u8(0xdb2777, 0.36),
            ink: rgba_u8(0xbe185d, 1.0),
            dot: rgba_u8(0xdb2777, 1.0),
        },
        (_, ThemeMode::Light) => LabelColorTokens {
            bg: rgba_u8(0xf1f5f9, 1.0),
            border: rgba_u8(0x64748b, 0.36),
            ink: rgba_u8(0x334155, 1.0),
            dot: rgba_u8(0x64748b, 1.0),
        },
    }
}

/// Returns a theme-aware foreground ink for a legacy semantic status hex
/// (e.g. from `status_badge_meta` or workflow/PR helpers) so text stays
/// legible in both Dark and Light modes across all 16 palettes.
pub fn status_ink_for_hex(hex: u32, p: &ThemeTokens) -> Rgba {
    match hex {
        0x22c55e | 0x16a34a | 0x4ade80 | 0x86efac | 0xbbf7d0 | 0x10b981 => p.status_positive_ink,
        0xf59e0b | 0xd97706 | 0xfbbf24 | 0xfcd34d | 0xfde68a | 0xeab308 => p.accent_amber_ink,
        0xef4444 | 0xdc2626 | 0xb91c1c | 0xf87171 | 0xfca5a5 | 0xfecaca => p.status_negative_ink,
        0x06b6d4 | 0x0891b2 | 0x22d3ee | 0x67e8f9 | 0xa5f3fc | 0x14b8a6 | 0x2dd4bf => {
            p.diff_renamed_ink
        }
        0x3b82f6 | 0x2563eb | 0x1d4ed8 | 0x60a5fa | 0x93c5fd | 0xbfdbfe | 0xdbeafe => p.link_ink,
        0xa855f7 | 0xc084fc | 0xd8b4fe | 0xe9d5ff => p.link_ink,
        0x71717a | 0x52525b | 0x94a3b8 | 0xa1a1aa => p.text_muted,
        0xd4d4d8 | 0xe4e4e7 => p.text_secondary,
        _ => p.text_primary,
    }
}

/// Returns a translucent tint derived from [`status_ink_for_hex`] for badges
/// and subtle status surfaces across Dark and Light modes.
pub fn status_tint_for_hex(hex: u32, alpha: f32, p: &ThemeTokens) -> Rgba {
    Rgba {
        a: alpha,
        ..status_ink_for_hex(hex, p)
    }
}

/// Translucent scrim painted behind full-window modals and the image lightbox.
/// Dark mode tints the active scheme's deepest surface (`bg_deep`); Light mode
/// uses a subtle slate dim matching the Go reference (`.chat-wf-modal-backdrop`).
pub fn modal_backdrop_color(mode: ThemeMode, p: &ThemeTokens) -> Rgba {
    match mode {
        ThemeMode::Dark => Rgba {
            a: 0.68,
            ..p.bg_deep
        },
        ThemeMode::Light => rgba_u8(0x0f172a, 0.32),
    }
}

/// Swatch preview metadata for one polarity of a color scheme (port of
/// `ColorSchemeMeta`/`VariantMeta` in `lib/theme.ts`).
#[derive(Debug, Clone, Copy)]
pub struct VariantMeta {
    pub flavor_label: &'static str,
    pub swatches: [u32; 4],
}

#[derive(Debug, Clone, Copy)]
pub struct ColorSchemeMeta {
    pub id: ColorSchemeId,
    pub label: &'static str,
    pub dark: VariantMeta,
    pub light: VariantMeta,
}

/// Theme picker metadata, ported verbatim from spec table / `lib/theme.ts`.
pub const COLOR_SCHEME_META: [ColorSchemeMeta; 8] = [
    ColorSchemeMeta {
        id: ColorSchemeId::Default,
        label: "Default",
        dark: VariantMeta {
            flavor_label: "Slate",
            swatches: [0x0e1015, 0x171a22, 0x60a5fa, 0xf8fafc],
        },
        light: VariantMeta {
            flavor_label: "Slate",
            swatches: [0xf4f5f7, 0xffffff, 0x2563eb, 0x0f172a],
        },
    },
    ColorSchemeMeta {
        id: ColorSchemeId::Gruvbox,
        label: "Gruvbox",
        dark: VariantMeta {
            flavor_label: "Dark",
            swatches: [0x282828, 0x32302f, 0xfabd2f, 0xebdbb2],
        },
        light: VariantMeta {
            flavor_label: "Light",
            swatches: [0xfbf1c7, 0xf2e5bc, 0xb57614, 0x3c3836],
        },
    },
    ColorSchemeMeta {
        id: ColorSchemeId::Catppuccin,
        label: "Catppuccin",
        dark: VariantMeta {
            flavor_label: "Mocha",
            swatches: [0x1e1e2e, 0x242438, 0xcba6f7, 0xcdd6f4],
        },
        light: VariantMeta {
            flavor_label: "Latte",
            swatches: [0xeff1f5, 0xffffff, 0x8839ef, 0x4c4f69],
        },
    },
    ColorSchemeMeta {
        id: ColorSchemeId::RosePine,
        label: "Rosé Pine",
        dark: VariantMeta {
            flavor_label: "Main",
            swatches: [0x191724, 0x1f1d2e, 0xebbcba, 0xe0def4],
        },
        light: VariantMeta {
            flavor_label: "Dawn",
            swatches: [0xfaf4ed, 0xfffaf3, 0xd7827e, 0x575279],
        },
    },
    ColorSchemeMeta {
        id: ColorSchemeId::TokyoNight,
        label: "Tokyo Night",
        dark: VariantMeta {
            flavor_label: "Night",
            swatches: [0x1a1b26, 0x24283b, 0x7aa2f7, 0xc0caf5],
        },
        light: VariantMeta {
            flavor_label: "Day",
            swatches: [0xe1e2e7, 0xf0f1f5, 0x2e7de9, 0x3760bf],
        },
    },
    ColorSchemeMeta {
        id: ColorSchemeId::Nord,
        label: "Nord",
        dark: VariantMeta {
            flavor_label: "Polar Night",
            swatches: [0x2e3440, 0x3b4252, 0x88c0d0, 0xeceff4],
        },
        light: VariantMeta {
            flavor_label: "Snow Storm",
            swatches: [0xeceff4, 0xf8fafc, 0x5e81ac, 0x2e3440],
        },
    },
    ColorSchemeMeta {
        id: ColorSchemeId::Everforest,
        label: "Everforest",
        dark: VariantMeta {
            flavor_label: "Dark",
            swatches: [0x2d353b, 0x343f44, 0xa7c080, 0xd3c6aa],
        },
        light: VariantMeta {
            flavor_label: "Light",
            swatches: [0xfdf6e3, 0xf4f0d9, 0x8da101, 0x5c6a72],
        },
    },
    ColorSchemeMeta {
        id: ColorSchemeId::Solarized,
        label: "Solarized",
        dark: VariantMeta {
            flavor_label: "Dark",
            swatches: [0x002b36, 0x073642, 0x268bd2, 0x93a1a1],
        },
        light: VariantMeta {
            flavor_label: "Light",
            swatches: [0xfdf6e3, 0xeee8d5, 0x268bd2, 0x586e75],
        },
    },
];

/// Composites `fg` (with alpha) over opaque `bg`, returning an opaque color.
/// Used for `menu_bg` on light themes where CSS stores `rgba(card, 0.96)`.
pub fn opaque_over(fg: Rgba, bg: Rgba) -> Rgba {
    let a = fg.a.clamp(0.0, 1.0);
    Rgba {
        r: fg.r * a + bg.r * (1.0 - a),
        g: fg.g * a + bg.g * (1.0 - a),
        b: fg.b * a + bg.b * (1.0 - a),
        a: 1.0,
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct ThemeSettingsPayload {
    schema: u32,
    mode: String,
    color_scheme: String,
}

/// Loads the persisted theme selection; any missing/corrupt/unknown data
/// falls back to [`ThemeSelection::default`] with a stderr warning.
pub fn load_theme(store: Option<&SettingsStore>) -> ThemeSelection {
    let Some(store) = store else {
        return ThemeSelection::default();
    };
    let raw = match store.get_kv(THEME_SETTING_BUCKET, THEME_SETTING_KEY) {
        Ok(Some(raw)) => raw,
        Ok(None) => return ThemeSelection::default(),
        Err(err) => {
            eprintln!("agent-desk: failed to read {THEME_SETTING_KEY}: {err}");
            return ThemeSelection::default();
        }
    };
    let payload: ThemeSettingsPayload = match serde_json::from_str(&raw) {
        Ok(payload) => payload,
        Err(err) => {
            eprintln!("agent-desk: corrupt {THEME_SETTING_KEY}: {err}");
            return ThemeSelection::default();
        }
    };
    if payload.schema != THEME_SCHEMA {
        eprintln!(
            "agent-desk: unsupported {THEME_SETTING_KEY} schema {}",
            payload.schema
        );
        return ThemeSelection::default();
    }
    let mode = match payload.mode.as_str() {
        "dark" => ThemeMode::Dark,
        "light" => ThemeMode::Light,
        other => {
            eprintln!("agent-desk: unknown theme mode {other:?}, using dark");
            ThemeMode::Dark
        }
    };
    let scheme = ColorSchemeId::from_id(&payload.color_scheme).unwrap_or_else(|| {
        eprintln!(
            "agent-desk: unknown color scheme {:?}, using default",
            payload.color_scheme
        );
        ColorSchemeId::Default
    });
    ThemeSelection { scheme, mode }
}

/// Persists the theme selection. `None` store is a no-op; write errors are
/// returned but never crash the app.
pub fn save_theme(store: Option<&SettingsStore>, sel: &ThemeSelection) -> Result<(), String> {
    let Some(store) = store else {
        return Ok(());
    };
    let payload = ThemeSettingsPayload {
        schema: THEME_SCHEMA,
        mode: match sel.mode {
            ThemeMode::Dark => "dark",
            ThemeMode::Light => "light",
        }
        .to_string(),
        color_scheme: sel.scheme.as_id().to_string(),
    };
    let raw = serde_json::to_string(&payload)
        .map_err(|err| format!("failed to serialize {THEME_SETTING_KEY}: {err}"))?;
    store
        .set_kv(THEME_SETTING_BUCKET, THEME_SETTING_KEY, &raw)
        .map_err(|err| format!("failed to save {THEME_SETTING_KEY}: {err}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_desk_core::settings_store::SettingsStore;
    use gpui::Rgba;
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
                "agent-desk-theme-{label}-{}-{nanos}",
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

    fn to_hex8(c: Rgba) -> u32 {
        let r = (c.r.clamp(0.0, 1.0) * 255.0).round() as u32;
        let g = (c.g.clamp(0.0, 1.0) * 255.0).round() as u32;
        let b = (c.b.clamp(0.0, 1.0) * 255.0).round() as u32;
        let a = (c.a.clamp(0.0, 1.0) * 255.0).round() as u32;
        (r << 24) | (g << 16) | (b << 8) | a
    }

    #[test]
    fn all_sixteen_palettes_exist_and_are_distinct() {
        for scheme in ColorSchemeId::ALL {
            let dark = palette(scheme, ThemeMode::Dark);
            let light = palette(scheme, ThemeMode::Light);
            assert_ne!(
                to_hex8(dark.bg_deep),
                to_hex8(light.bg_deep),
                "{scheme:?} dark/light bg_deep must differ"
            );
        }
        // Spot-check that different schemes actually differ.
        let gruvbox = palette(ColorSchemeId::Gruvbox, ThemeMode::Dark);
        let nord = palette(ColorSchemeId::Nord, ThemeMode::Dark);
        assert_ne!(to_hex8(gruvbox.bg_deep), to_hex8(nord.bg_deep));
    }

    #[test]
    fn default_palette_matches_go_design_tokens() {
        let dark = palette(ColorSchemeId::Default, ThemeMode::Dark);
        assert_eq!(to_hex8(dark.bg_deep), 0x08090cff);
        assert_eq!(to_hex8(dark.bg_session_list), 0x13161eff);
        assert_eq!(to_hex8(dark.accent_primary), 0x60a5faff);
        assert_eq!(to_hex8(dark.status_positive), 0x34d399ff);

        let light = palette(ColorSchemeId::Default, ThemeMode::Light);
        assert_eq!(to_hex8(light.bg_deep), 0xebedf2ff);
        assert_eq!(to_hex8(light.text_primary), 0x0f172aff);
        assert_eq!(to_hex8(light.accent_primary), 0x2563ebff);
    }

    #[test]
    fn gruvbox_and_catppuccin_light_tokens_match_go() {
        let gruvbox = palette(ColorSchemeId::Gruvbox, ThemeMode::Light);
        assert_eq!(to_hex8(gruvbox.bg_page), 0xfbf1c7ff);
        assert_eq!(to_hex8(gruvbox.bg_card), 0xf2e5bcff);
        assert_eq!(to_hex8(gruvbox.accent_primary), 0xb57614ff);
        assert_eq!(to_hex8(gruvbox.text_primary), 0x3c3836ff);

        let catppuccin = palette(ColorSchemeId::Catppuccin, ThemeMode::Light);
        assert_eq!(to_hex8(catppuccin.bg_page), 0xeff1f5ff);
        assert_eq!(to_hex8(catppuccin.bg_card), 0xffffffff);
        assert_eq!(to_hex8(catppuccin.accent_primary), 0x8839efff);
        assert_eq!(to_hex8(catppuccin.text_primary), 0x4c4f69ff);
    }

    #[test]
    fn alpha_tokens_preserve_alpha() {
        let dark = palette(ColorSchemeId::Default, ThemeMode::Dark);
        // rgba(255,255,255,0.14) -> alpha ~0.14; rgba(248,250,252,0.40) -> ~0.40
        assert!((dark.border_hairline.a - 0.14).abs() < 0.01);
        assert!((dark.focus_ring.a - 0.40).abs() < 0.01);
        assert!(dark.bg_deep.a > 0.99);
    }

    #[test]
    fn color_scheme_ids_roundtrip_and_normalize_unknown_to_default() {
        for scheme in ColorSchemeId::ALL {
            assert_eq!(ColorSchemeId::from_id(scheme.as_id()), Some(scheme));
        }
        assert_eq!(
            ColorSchemeId::from_id(" Gruvbox "),
            Some(ColorSchemeId::Gruvbox)
        );
        assert_eq!(
            ColorSchemeId::from_id("TOKYO-NIGHT"),
            Some(ColorSchemeId::TokyoNight)
        );
        assert_eq!(ColorSchemeId::from_id("not-a-scheme"), None);
        assert_eq!(ColorSchemeId::from_id(""), None);
    }

    #[test]
    fn opaque_over_composites_alpha_over_background() {
        let fg = Rgba {
            r: 1.0,
            g: 0.0,
            b: 0.0,
            a: 0.5,
        };
        let bg = Rgba {
            r: 0.0,
            g: 0.0,
            b: 1.0,
            a: 1.0,
        };
        let out = opaque_over(fg, bg);
        assert!((out.a - 1.0).abs() < f32::EPSILON);
        assert!((out.r - 0.5).abs() < 0.001);
        assert!((out.g - 0.0).abs() < 0.001);
        assert!((out.b - 0.5).abs() < 0.001);
    }

    #[test]
    fn content_surfaces_follow_palette_in_both_dark_and_light() {
        // Dark: every column tracks the palette tokens.
        let dark_p = palette(ColorSchemeId::Gruvbox, ThemeMode::Dark);
        let dark = content_surfaces(ThemeMode::Dark, dark_p);
        assert_eq!(to_hex8(dark.root_bg), to_hex8(dark_p.bg_deep));
        assert_eq!(to_hex8(dark.col2_bg), to_hex8(dark_p.bg_session_list));
        assert_eq!(to_hex8(dark.col2_border), to_hex8(dark_p.border_hairline));
        assert_eq!(to_hex8(dark.col3_bg), to_hex8(dark_p.bg_session_detail));

        // Light: Part 3 enables theme surfaces for all three columns.
        for scheme in ColorSchemeId::ALL {
            let light_p = palette(scheme, ThemeMode::Light);
            let light = content_surfaces(ThemeMode::Light, light_p);
            assert_eq!(
                to_hex8(light.root_bg),
                to_hex8(light_p.bg_deep),
                "{scheme:?} root"
            );
            assert_eq!(
                to_hex8(light.col2_bg),
                to_hex8(light_p.bg_session_list),
                "{scheme:?} col2"
            );
            assert_eq!(
                to_hex8(light.col2_border),
                to_hex8(light_p.border_hairline),
                "{scheme:?} border"
            );
            assert_eq!(
                to_hex8(light.col3_bg),
                to_hex8(light_p.bg_session_detail),
                "{scheme:?} col3"
            );
        }
    }

    #[test]
    fn theme_selection_load_save_roundtrip_with_settings_store() {
        let dir = TempDir::new("roundtrip");
        let store = SettingsStore::open(dir.path().join("state.db")).expect("open store");

        // Missing key -> default.
        let loaded = load_theme(Some(&store));
        assert_eq!(loaded, ThemeSelection::default());

        // Roundtrip a non-default selection.
        let sel = ThemeSelection {
            scheme: ColorSchemeId::Catppuccin,
            mode: ThemeMode::Light,
        };
        save_theme(Some(&store), &sel).expect("save theme");
        assert_eq!(load_theme(Some(&store)), sel);

        // Corrupt JSON -> default, no panic.
        store
            .set_kv("setting", "desktop_theme_v1", "{not json")
            .expect("write corrupt");
        assert_eq!(load_theme(Some(&store)), ThemeSelection::default());

        // Unknown scheme id -> default scheme but keep mode if valid.
        store
            .set_kv(
                "setting",
                "desktop_theme_v1",
                r#"{"schema":1,"mode":"light","color_scheme":"bogus"}"#,
            )
            .expect("write bogus");
        let recovered = load_theme(Some(&store));
        assert_eq!(recovered.scheme, ColorSchemeId::Default);
        assert_eq!(recovered.mode, ThemeMode::Light);

        // None store -> default on load; save is a no-op success.
        assert_eq!(load_theme(None), ThemeSelection::default());
        assert!(save_theme(None, &sel).is_ok());
    }

    #[test]
    fn label_color_tokens_cover_eight_colors_dark_and_light_with_slate_fallback() {
        let names = [
            "blue", "red", "purple", "amber", "green", "teal", "pink", "slate",
        ];
        for name in names {
            let dark = label_color_tokens(name, ThemeMode::Dark);
            let light = label_color_tokens(name, ThemeMode::Light);
            assert_ne!(
                dark.bg, light.bg,
                "{name} bg must differ between dark/light"
            );
            assert_ne!(
                dark.ink, light.ink,
                "{name} ink must differ between dark/light"
            );
            assert_ne!(
                dark.dot, light.dot,
                "{name} dot must differ between dark/light"
            );
        }
        assert_eq!(
            label_color_tokens(" Blue ", ThemeMode::Dark),
            label_color_tokens("blue", ThemeMode::Dark)
        );
        assert_eq!(
            label_color_tokens("unknown", ThemeMode::Light),
            label_color_tokens("slate", ThemeMode::Light)
        );
        assert_eq!(
            label_color_tokens("", ThemeMode::Dark),
            label_color_tokens("slate", ThemeMode::Dark)
        );
    }

    #[test]
    fn content_surfaces_light_mode_uses_theme_for_col2_and_col3() {
        let p = palette(ColorSchemeId::Default, ThemeMode::Light);
        let s = content_surfaces(ThemeMode::Light, p);
        assert_eq!(s.root_bg, p.bg_deep);
        assert_eq!(s.col2_bg, p.bg_session_list);
        assert_eq!(s.col2_border, p.border_hairline);
        assert_eq!(s.col3_bg, p.bg_session_detail);
    }

    #[test]
    fn toggle_mode_flips_dark_light() {
        let mut sel = ThemeSelection::default();
        assert_eq!(sel.mode, ThemeMode::Dark);
        sel.toggle_mode();
        assert_eq!(sel.mode, ThemeMode::Light);
        sel.toggle_mode();
        assert_eq!(sel.mode, ThemeMode::Dark);
        sel.set_scheme(ColorSchemeId::Nord);
        assert_eq!(sel.scheme, ColorSchemeId::Nord);
    }

    #[test]
    fn status_ink_for_hex_adapts_across_all_sixteen_palettes() {
        for scheme in ColorSchemeId::ALL {
            for mode in [ThemeMode::Dark, ThemeMode::Light] {
                let p = palette(scheme, mode);
                assert_eq!(status_ink_for_hex(0x22c55e, p), p.status_positive_ink);
                assert_eq!(status_ink_for_hex(0xf59e0b, p), p.accent_amber_ink);
                assert_eq!(status_ink_for_hex(0xef4444, p), p.status_negative_ink);
                assert_eq!(status_ink_for_hex(0x06b6d4, p), p.diff_renamed_ink);
                assert_eq!(status_ink_for_hex(0x3b82f6, p), p.link_ink);
                assert_eq!(status_ink_for_hex(0x71717a, p), p.text_muted);
                assert_eq!(status_ink_for_hex(0xf4f4f5, p), p.text_primary);
                let tint = status_tint_for_hex(0x22c55e, 0.2, p);
                assert!((tint.a - 0.2).abs() < 1e-4);
                assert_eq!(tint.r, p.status_positive_ink.r);
            }
        }
    }

    #[test]
    fn modal_backdrop_color_uses_dark_scrim_in_dark_mode_and_subtle_dim_in_light_mode() {
        for scheme in ColorSchemeId::ALL {
            let dark_p = palette(scheme, ThemeMode::Dark);
            let dark = modal_backdrop_color(ThemeMode::Dark, dark_p);
            assert!((dark.a - 0.68).abs() < 1e-4, "{scheme:?} dark alpha");
            assert_eq!(dark.r, dark_p.bg_deep.r, "{scheme:?} dark r");
            assert_eq!(dark.g, dark_p.bg_deep.g, "{scheme:?} dark g");
            assert_eq!(dark.b, dark_p.bg_deep.b, "{scheme:?} dark b");
            let dark_luma = 0.2126 * dark.r + 0.7152 * dark.g + 0.0722 * dark.b;
            assert!(
                dark_luma < 0.25,
                "{scheme:?} dark backdrop must be dark, got luma {dark_luma}"
            );

            let light_p = palette(scheme, ThemeMode::Light);
            let light = modal_backdrop_color(ThemeMode::Light, light_p);
            assert!((light.a - 0.32).abs() < 1e-4, "{scheme:?} light alpha");
            let light_luma = 0.2126 * light.r + 0.7152 * light.g + 0.0722 * light.b;
            assert!(
                light_luma < 0.2,
                "{scheme:?} light backdrop should use a dark translucent slate tint"
            );
        }
    }
}
