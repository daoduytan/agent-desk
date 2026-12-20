//! Generated color palette tables for `theme.rs`.
//! Values ported verbatim from `../agent-manager/web/src/themes.css` and
//! `styles.css` `:root` / `:root[data-theme="light"]` blocks. Do not edit by
//! hand — regenerate from the Go CSS sources.

use super::{ColorSchemeId, ThemeMode, ThemeTokens};
use gpui::rgba;
use std::sync::LazyLock;

fn default_dark() -> ThemeTokens {
    ThemeTokens {
        bg_deep: rgba(0x08090cff),                      // --bg-deep: #08090c
        bg_page: rgba(0x0e1015ff),                      // --bg-page: #0e1015
        bg_session_list: rgba(0x13161eff),              // --bg-session-list: #13161e
        bg_session_hover: rgba(0x1e2433ff),             // --bg-session-hover: #1e2433
        bg_session_detail: rgba(0x0b0d12ff),            // --bg-session-detail: #0b0d12
        bg_card: rgba(0x171a22ff),                      // --bg-card: #171a22
        bg_raised: rgba(0x222631ff),                    // --bg-raised: #222631
        bg_hover: rgba(0x2d3240ff),                     // --bg-hover: #2d3240
        border_hairline: rgba(0xffffff24), // --border-hairline: rgba(255, 255, 255, 0.14)
        border_strong: rgba(0xffffff47),   // --border-strong: rgba(255, 255, 255, 0.28)
        card_last_border: rgba(0xffffff57), // --card-last-border: rgba(255, 255, 255, 0.34)
        focus_ring: rgba(0xf8fafc66),      // --focus-ring: rgba(248, 250, 252, 0.40)
        text_primary: rgba(0xf8fafcff),    // --text-primary: #f8fafc
        text_secondary: rgba(0xcbd5e1ff),  // --text-secondary: #cbd5e1
        text_muted: rgba(0x94a3b8ff),      // --text-muted: #94a3b8
        btn_primary_bg: rgba(0xffffffff),  // --btn-primary-bg: #ffffff
        btn_primary_hover: rgba(0xe2e8f0ff), // --btn-primary-hover: #e2e8f0
        btn_primary_ink: rgba(0x08090cff), // --btn-primary-ink: #08090c
        btn_primary_highlight: rgba(0xffffff33), // --btn-primary-highlight: rgba(255, 255, 255, 0.20)
        chip_active_count: rgba(0x334155ff),     // --chip-active-count: #334155
        accent_primary: rgba(0x60a5faff),        // --accent-primary: #60a5fa
        accent_amber: rgba(0xf59e0bff),          // --accent-amber: #f59e0b
        accent_amber_ink: rgba(0xfcd34dff),      // --accent-amber-ink: #fcd34d
        accent_amber_surface: rgba(0x261d0eff),  // --accent-amber-surface: #261d0e
        accent_amber_hover: rgba(0x332612ff),    // --accent-amber-hover: #332612
        accent_amber_border: rgba(0xfbbf2485),   // --accent-amber-border: rgba(251, 191, 36, 0.52)
        accent_amber_border_hover: rgba(0xfbbf24b8), // --accent-amber-border-hover: rgba(251, 191, 36, 0.72)
        option_check_ink: rgba(0x08090cff),          // --option-check-ink: #08090c
        status_positive: rgba(0x34d399ff),           // --status-positive: #34d399
        status_positive_ink: rgba(0x6ee7b7ff),       // --status-positive-ink: #6ee7b7
        status_positive_surface: rgba(0x102a22ff),   // --status-positive-surface: #102a22
        status_positive_hover: rgba(0x163a2eff),     // --status-positive-hover: #163a2e
        status_positive_border: rgba(0x34d3997a), // --status-positive-border: rgba(52, 211, 153, 0.48)
        status_positive_border_hover: rgba(0x34d399ad), // --status-positive-border-hover: rgba(52, 211, 153, 0.68)
        status_negative: rgba(0xf87171ff),              // --status-negative: #f87171
        status_negative_ink: rgba(0xfecacaff),          // --status-negative-ink: #fecaca
        status_negative_surface: rgba(0xf8717129), // --status-negative-surface: rgba(248, 113, 113, 0.16)
        status_negative_border: rgba(0xf871717a), // --status-negative-border: rgba(248, 113, 113, 0.48)
        msg_user_bg: rgba(0x252c3dff),            // --msg-user-bg: #252c3d
        msg_user_border: rgba(0x93c5fd4c),        // --msg-user-border: rgba(147, 197, 253, 0.30)
        msg_user_ink: rgba(0xffffffff),           // --msg-user-ink: #ffffff
        code_inline_ink: rgba(0xfde68aff),        // --code-inline-ink: #fde68a
        link_ink: rgba(0x93c5fdff),               // --link-ink: #93c5fd
        link_underline: rgba(0x93c5fd8c),         // --link-underline: rgba(147, 197, 253, 0.55)
        diff_add_bg: rgba(0x34d3991c),            // --diff-add-bg: rgba(52, 211, 153, 0.11)
        diff_add_gutter_bg: rgba(0x34d39930),     // --diff-add-gutter-bg: rgba(52, 211, 153, 0.19)
        diff_add_ink: rgba(0x6ee7b7ff),           // --diff-add-ink: #6ee7b7
        diff_del_bg: rgba(0xf871711f),            // --diff-del-bg: rgba(248, 113, 113, 0.12)
        diff_del_gutter_bg: rgba(0xf8717133),     // --diff-del-gutter-bg: rgba(248, 113, 113, 0.20)
        diff_del_ink: rgba(0xfecacaff),           // --diff-del-ink: #fecaca
        diff_hunk_bg: rgba(0x93c5fd1a),           // --diff-hunk-bg: rgba(147, 197, 253, 0.10)
        diff_hunk_ink: rgba(0x93c5fdff),          // --diff-hunk-ink: #93c5fd
        diff_renamed_ink: rgba(0xfcd34dff),       // --diff-renamed-ink: #fcd34d
        menu_bg: rgba(0x181b23ff), // --menu-bg: color-mix(in srgb, var(--bg-card) 92%, var(--bg-raised))
        menu_border: rgba(0xffffff1f), // --menu-border: rgba(255, 255, 255, 0.12)
        menu_hover_bg: rgba(0xffffff13), // --menu-hover-bg: rgba(255, 255, 255, 0.075)
        menu_active_bg: rgba(0xffffff1c), // --menu-active-bg: rgba(255, 255, 255, 0.11)
        menu_divider: rgba(0xffffff14), // --menu-divider: rgba(255, 255, 255, 0.08)
        lifecycle_active_ink: rgba(0x60a5faff), // --lifecycle-active-ink: #60a5fa
        lifecycle_on_hold_ink: rgba(0xfbbf24ff), // --lifecycle-on-hold-ink: #fbbf24
        lifecycle_complete_ink: rgba(0x4ade80ff), // --lifecycle-complete-ink: #4ade80
        lifecycle_dropped_ink: rgba(0x94a3b8ff), // --lifecycle-dropped-ink: #94a3b8
    }
}

fn default_light() -> ThemeTokens {
    ThemeTokens {
        bg_deep: rgba(0xebedf2ff),                      // --bg-deep: #ebedf2
        bg_page: rgba(0xf4f5f7ff),                      // --bg-page: #f4f5f7
        bg_session_list: rgba(0xf4f6f9ff),              // --bg-session-list: #f4f6f9
        bg_session_hover: rgba(0xe4eaf3ff),             // --bg-session-hover: #e4eaf3
        bg_session_detail: rgba(0xffffffff),            // --bg-session-detail: #ffffff
        bg_card: rgba(0xffffffff),                      // --bg-card: #ffffff
        bg_raised: rgba(0xf1f3f6ff),                    // --bg-raised: #f1f3f6
        bg_hover: rgba(0xe5e8eeff),                     // --bg-hover: #e5e8ee
        border_hairline: rgba(0x0f172a21),              // --border-hairline: rgba(15, 23, 42, 0.13)
        border_strong: rgba(0x0f172a47),                // --border-strong: rgba(15, 23, 42, 0.28)
        card_last_border: rgba(0x0f172a5c), // --card-last-border: rgba(15, 23, 42, 0.36)
        focus_ring: rgba(0x0f172a5c),       // --focus-ring: rgba(15, 23, 42, 0.36)
        text_primary: rgba(0x0f172aff),     // --text-primary: #0f172a
        text_secondary: rgba(0x334155ff),   // --text-secondary: #334155
        text_muted: rgba(0x475569ff),       // --text-muted: #475569
        btn_primary_bg: rgba(0x0f172aff),   // --btn-primary-bg: #0f172a
        btn_primary_hover: rgba(0x1e293bff), // --btn-primary-hover: #1e293b
        btn_primary_ink: rgba(0xffffffff),  // --btn-primary-ink: #ffffff
        btn_primary_highlight: rgba(0xffffff1a), // --btn-primary-highlight: rgba(255, 255, 255, 0.10)
        chip_active_count: rgba(0xcbd5e1ff),     // --chip-active-count: #cbd5e1
        accent_primary: rgba(0x2563ebff),        // --accent-primary: #2563eb
        accent_amber: rgba(0xd97706ff),          // --accent-amber: #d97706
        accent_amber_ink: rgba(0x92400eff),      // --accent-amber-ink: #92400e
        accent_amber_surface: rgba(0xfffbebff),  // --accent-amber-surface: #fffbeb
        accent_amber_hover: rgba(0xfef3c7ff),    // --accent-amber-hover: #fef3c7
        accent_amber_border: rgba(0xd9770673),   // --accent-amber-border: rgba(217, 119, 6, 0.45)
        accent_amber_border_hover: rgba(0xd97706b8), // --accent-amber-border-hover: rgba(217, 119, 6, 0.72)
        option_check_ink: rgba(0xffffffff),          // --option-check-ink: #ffffff
        status_positive: rgba(0x16a34aff),           // --status-positive: #16a34a
        status_positive_ink: rgba(0x15803dff),       // --status-positive-ink: #15803d
        status_positive_surface: rgba(0xecfdf5ff),   // --status-positive-surface: #ecfdf5
        status_positive_hover: rgba(0xd1fae5ff),     // --status-positive-hover: #d1fae5
        status_positive_border: rgba(0x16a34a6b), // --status-positive-border: rgba(22, 163, 74, 0.42)
        status_positive_border_hover: rgba(0x16a34aad), // --status-positive-border-hover: rgba(22, 163, 74, 0.68)
        status_negative: rgba(0xdc2626ff),              // --status-negative: #dc2626
        status_negative_ink: rgba(0x991b1bff),          // --status-negative-ink: #991b1b
        status_negative_surface: rgba(0xfef2f2ff),      // --status-negative-surface: #fef2f2
        status_negative_border: rgba(0xdc26266b), // --status-negative-border: rgba(220, 38, 38, 0.42)
        msg_user_bg: rgba(0xeff6ffff),            // --msg-user-bg: #eff6ff
        msg_user_border: rgba(0x2563eb47),        // --msg-user-border: rgba(37, 99, 235, 0.28)
        msg_user_ink: rgba(0x0f172aff),           // --msg-user-ink: #0f172a
        code_inline_ink: rgba(0x9a3412ff),        // --code-inline-ink: #9a3412
        link_ink: rgba(0x1d4ed8ff),               // --link-ink: #1d4ed8
        link_underline: rgba(0x1d4ed873),         // --link-underline: rgba(29, 78, 216, 0.45)
        diff_add_bg: rgba(0xecfdf5ff),            // --diff-add-bg: #ecfdf5
        diff_add_gutter_bg: rgba(0xd1fae5ff),     // --diff-add-gutter-bg: #d1fae5
        diff_add_ink: rgba(0x166534ff),           // --diff-add-ink: #166534
        diff_del_bg: rgba(0xfef2f2ff),            // --diff-del-bg: #fef2f2
        diff_del_gutter_bg: rgba(0xfee2e2ff),     // --diff-del-gutter-bg: #fee2e2
        diff_del_ink: rgba(0x991b1bff),           // --diff-del-ink: #991b1b
        diff_hunk_bg: rgba(0xeff6ffff),           // --diff-hunk-bg: #eff6ff
        diff_hunk_ink: rgba(0x1d4ed8ff),          // --diff-hunk-ink: #1d4ed8
        diff_renamed_ink: rgba(0xb45309ff),       // --diff-renamed-ink: #b45309
        menu_bg: rgba(0xfffffff0),                // --menu-bg: rgba(255, 255, 255, 0.94)
        menu_border: rgba(0x0f172a1a),            // --menu-border: rgba(15, 23, 42, 0.10)
        menu_hover_bg: rgba(0x0f172a0e),          // --menu-hover-bg: rgba(15, 23, 42, 0.055)
        menu_active_bg: rgba(0x0f172a16),         // --menu-active-bg: rgba(15, 23, 42, 0.085)
        menu_divider: rgba(0x0f172a14),           // --menu-divider: rgba(15, 23, 42, 0.08)
        lifecycle_active_ink: rgba(0x2563ebff),   // --lifecycle-active-ink: #2563eb
        lifecycle_on_hold_ink: rgba(0xd97706ff),  // --lifecycle-on-hold-ink: #d97706
        lifecycle_complete_ink: rgba(0x16a34aff), // --lifecycle-complete-ink: #16a34a
        lifecycle_dropped_ink: rgba(0x64748bff),  // --lifecycle-dropped-ink: #64748b
    }
}

fn gruvbox_dark() -> ThemeTokens {
    ThemeTokens {
        bg_deep: rgba(0x1d2021ff),                      // --bg-deep: #1d2021
        bg_page: rgba(0x282828ff),                      // --bg-page: #282828
        bg_session_list: rgba(0x232323ff),              // --bg-session-list: #232323
        bg_session_hover: rgba(0x33302eff),             // --bg-session-hover: #33302e
        bg_session_detail: rgba(0x242424ff),            // --bg-session-detail: #242424
        bg_card: rgba(0x32302fff),                      // --bg-card: #32302f
        bg_raised: rgba(0x3c3836ff),                    // --bg-raised: #3c3836
        bg_hover: rgba(0x504945ff),                     // --bg-hover: #504945
        border_hairline: rgba(0xebdbb224), // --border-hairline: rgba(235, 219, 178, 0.14)
        border_strong: rgba(0xebdbb247),   // --border-strong: rgba(235, 219, 178, 0.28)
        card_last_border: rgba(0xebdbb257), // --card-last-border: rgba(235, 219, 178, 0.34)
        focus_ring: rgba(0xfabd2f7a),      // --focus-ring: rgba(250, 189, 47, 0.48)
        text_primary: rgba(0xebdbb2ff),    // --text-primary: #ebdbb2
        text_secondary: rgba(0xd5c4a1ff),  // --text-secondary: #d5c4a1
        text_muted: rgba(0xa89984ff),      // --text-muted: #a89984
        btn_primary_bg: rgba(0xebdbb2ff),  // --btn-primary-bg: #ebdbb2
        btn_primary_hover: rgba(0xfbf1c7ff), // --btn-primary-hover: #fbf1c7
        btn_primary_ink: rgba(0x1d2021ff), // --btn-primary-ink: #1d2021
        btn_primary_highlight: rgba(0xfbf1c733), // --btn-primary-highlight: rgba(251, 241, 199, 0.2)
        chip_active_count: rgba(0x504945ff),     // --chip-active-count: #504945
        accent_primary: rgba(0xfabd2fff),        // --accent-primary: #fabd2f
        accent_amber: rgba(0xfe8019ff),          // --accent-amber: #fe8019
        accent_amber_ink: rgba(0xfabd2fff),      // --accent-amber-ink: #fabd2f
        accent_amber_surface: rgba(0x362816ff),  // --accent-amber-surface: #362816
        accent_amber_hover: rgba(0x45331bff),    // --accent-amber-hover: #45331b
        accent_amber_border: rgba(0xfe801980),   // --accent-amber-border: rgba(254, 128, 25, 0.5)
        accent_amber_border_hover: rgba(0xfe8019b8), // --accent-amber-border-hover: rgba(254, 128, 25, 0.72)
        option_check_ink: rgba(0x1d2021ff),          // --option-check-ink: #1d2021
        status_positive: rgba(0xb8bb26ff),           // --status-positive: #b8bb26
        status_positive_ink: rgba(0xd5d86eff),       // --status-positive-ink: #d5d86e
        status_positive_surface: rgba(0x272d18ff),   // --status-positive-surface: #272d18
        status_positive_hover: rgba(0x333b1eff),     // --status-positive-hover: #333b1e
        status_positive_border: rgba(0xb8bb2675), // --status-positive-border: rgba(184, 187, 38, 0.46)
        status_positive_border_hover: rgba(0xb8bb26ad), // --status-positive-border-hover: rgba(184, 187, 38, 0.68)
        status_negative: rgba(0xfb4934ff),              // --status-negative: #fb4934
        status_negative_ink: rgba(0xfca59bff),          // --status-negative-ink: #fca59b
        status_negative_surface: rgba(0xfb493429), // --status-negative-surface: rgba(251, 73, 52, 0.16)
        status_negative_border: rgba(0xfb49347a), // --status-negative-border: rgba(251, 73, 52, 0.48)
        msg_user_bg: rgba(0x3c3836ff),            // --msg-user-bg: #3c3836
        msg_user_border: rgba(0xfabd2f57),        // --msg-user-border: rgba(250, 189, 47, 0.34)
        msg_user_ink: rgba(0xfbf1c7ff),           // --msg-user-ink: #fbf1c7
        code_inline_ink: rgba(0xfabd2fff),        // --code-inline-ink: #fabd2f
        link_ink: rgba(0x83a598ff),               // --link-ink: #83a598
        link_underline: rgba(0x83a5988c),         // --link-underline: rgba(131, 165, 152, 0.55)
        diff_add_bg: rgba(0xb8bb261f),            // --diff-add-bg: rgba(184, 187, 38, 0.12)
        diff_add_gutter_bg: rgba(0xb8bb2636),     // --diff-add-gutter-bg: rgba(184, 187, 38, 0.21)
        diff_add_ink: rgba(0xb8bb26ff),           // --diff-add-ink: #b8bb26
        diff_del_bg: rgba(0xfb493421),            // --diff-del-bg: rgba(251, 73, 52, 0.13)
        diff_del_gutter_bg: rgba(0xfb493438),     // --diff-del-gutter-bg: rgba(251, 73, 52, 0.22)
        diff_del_ink: rgba(0xfca59bff),           // --diff-del-ink: #fca59b
        diff_hunk_bg: rgba(0x83a5981f),           // --diff-hunk-bg: rgba(131, 165, 152, 0.12)
        diff_hunk_ink: rgba(0x83a598ff),          // --diff-hunk-ink: #83a598
        diff_renamed_ink: rgba(0xfabd2fff),       // --diff-renamed-ink: #fabd2f
        menu_bg: rgba(0x333130ff), // --menu-bg: color-mix(in srgb, var(--bg-card) 92%, var(--bg-raised))
        menu_border: rgba(0xebdbb224), // --menu-border: rgba(235, 219, 178, 0.14)
        menu_hover_bg: rgba(0xebdbb214), // --menu-hover-bg: rgba(235, 219, 178, 0.08)
        menu_active_bg: rgba(0xebdbb21f), // --menu-active-bg: rgba(235, 219, 178, 0.12)
        menu_divider: rgba(0xebdbb217), // --menu-divider: rgba(235, 219, 178, 0.09)
        lifecycle_active_ink: rgba(0x83a598ff), // --lifecycle-active-ink: #83a598
        lifecycle_on_hold_ink: rgba(0xfabd2fff), // --lifecycle-on-hold-ink: #fabd2f
        lifecycle_complete_ink: rgba(0xb8bb26ff), // --lifecycle-complete-ink: #b8bb26
        lifecycle_dropped_ink: rgba(0xa89984ff), // --lifecycle-dropped-ink: #a89984
    }
}

fn gruvbox_light() -> ThemeTokens {
    ThemeTokens {
        bg_deep: rgba(0xebdbb2ff),                      // --bg-deep: #ebdbb2
        bg_page: rgba(0xfbf1c7ff),                      // --bg-page: #fbf1c7
        bg_session_list: rgba(0xf5e9beff),              // --bg-session-list: #f5e9be
        bg_session_hover: rgba(0xe5d4a6ff),             // --bg-session-hover: #e5d4a6
        bg_session_detail: rgba(0xfdf6d8ff),            // --bg-session-detail: #fdf6d8
        bg_card: rgba(0xf2e5bcff),                      // --bg-card: #f2e5bc
        bg_raised: rgba(0xebdbb2ff),                    // --bg-raised: #ebdbb2
        bg_hover: rgba(0xd5c4a1ff),                     // --bg-hover: #d5c4a1
        border_hairline: rgba(0x3c383629),              // --border-hairline: rgba(60, 56, 54, 0.16)
        border_strong: rgba(0x3c383652),                // --border-strong: rgba(60, 56, 54, 0.32)
        card_last_border: rgba(0x3c383661), // --card-last-border: rgba(60, 56, 54, 0.38)
        focus_ring: rgba(0xb5761473),       // --focus-ring: rgba(181, 118, 20, 0.45)
        text_primary: rgba(0x3c3836ff),     // --text-primary: #3c3836
        text_secondary: rgba(0x504945ff),   // --text-secondary: #504945
        text_muted: rgba(0x665c54ff),       // --text-muted: #665c54
        btn_primary_bg: rgba(0x3c3836ff),   // --btn-primary-bg: #3c3836
        btn_primary_hover: rgba(0x282828ff), // --btn-primary-hover: #282828
        btn_primary_ink: rgba(0xfbf1c7ff),  // --btn-primary-ink: #fbf1c7
        btn_primary_highlight: rgba(0xfbf1c724), // --btn-primary-highlight: rgba(251, 241, 199, 0.14)
        chip_active_count: rgba(0xd5c4a1ff),     // --chip-active-count: #d5c4a1
        accent_primary: rgba(0xb57614ff),        // --accent-primary: #b57614
        accent_amber: rgba(0xaf3a03ff),          // --accent-amber: #af3a03
        accent_amber_ink: rgba(0x9d3403ff),      // --accent-amber-ink: #9d3403
        accent_amber_surface: rgba(0xf4dfbaff),  // --accent-amber-surface: #f4dfba
        accent_amber_hover: rgba(0xebd0a3ff),    // --accent-amber-hover: #ebd0a3
        accent_amber_border: rgba(0xaf3a036b),   // --accent-amber-border: rgba(175, 58, 3, 0.42)
        accent_amber_border_hover: rgba(0xaf3a03ad), // --accent-amber-border-hover: rgba(175, 58, 3, 0.68)
        option_check_ink: rgba(0xfbf1c7ff),          // --option-check-ink: #fbf1c7
        status_positive: rgba(0x79740eff),           // --status-positive: #79740e
        status_positive_ink: rgba(0x5d590aff),       // --status-positive-ink: #5d590a
        status_positive_surface: rgba(0xece9b8ff),   // --status-positive-surface: #ece9b8
        status_positive_hover: rgba(0xe1de9fff),     // --status-positive-hover: #e1de9f
        status_positive_border: rgba(0x79740e6b), // --status-positive-border: rgba(121, 116, 14, 0.42)
        status_positive_border_hover: rgba(0x79740ead), // --status-positive-border-hover: rgba(121, 116, 14, 0.68)
        status_negative: rgba(0x9d0006ff),              // --status-negative: #9d0006
        status_negative_ink: rgba(0x800005ff),          // --status-negative-ink: #800005
        status_negative_surface: rgba(0xf6d8c8ff),      // --status-negative-surface: #f6d8c8
        status_negative_border: rgba(0x9d000661), // --status-negative-border: rgba(157, 0, 6, 0.38)
        msg_user_bg: rgba(0xefe0b4ff),            // --msg-user-bg: #efe0b4
        msg_user_border: rgba(0xb576145c),        // --msg-user-border: rgba(181, 118, 20, 0.36)
        msg_user_ink: rgba(0x282828ff),           // --msg-user-ink: #282828
        code_inline_ink: rgba(0xaf3a03ff),        // --code-inline-ink: #af3a03
        link_ink: rgba(0x076678ff),               // --link-ink: #076678
        link_underline: rgba(0x07667873),         // --link-underline: rgba(7, 102, 120, 0.45)
        diff_add_bg: rgba(0xece9b8ff),            // --diff-add-bg: #ece9b8
        diff_add_gutter_bg: rgba(0xdfdc9eff),     // --diff-add-gutter-bg: #dfdc9e
        diff_add_ink: rgba(0x5d590aff),           // --diff-add-ink: #5d590a
        diff_del_bg: rgba(0xf6d8c8ff),            // --diff-del-bg: #f6d8c8
        diff_del_gutter_bg: rgba(0xecc2adff),     // --diff-del-gutter-bg: #ecc2ad
        diff_del_ink: rgba(0x9d0006ff),           // --diff-del-ink: #9d0006
        diff_hunk_bg: rgba(0xe2e8d4ff),           // --diff-hunk-bg: #e2e8d4
        diff_hunk_ink: rgba(0x076678ff),          // --diff-hunk-ink: #076678
        diff_renamed_ink: rgba(0xb57614ff),       // --diff-renamed-ink: #b57614
        menu_bg: rgba(0xf2e5bcf5),                // --menu-bg: rgba(242, 229, 188, 0.96)
        menu_border: rgba(0x3c383624),            // --menu-border: rgba(60, 56, 54, 0.14)
        menu_hover_bg: rgba(0x3c383612),          // --menu-hover-bg: rgba(60, 56, 54, 0.07)
        menu_active_bg: rgba(0x3c38361c),         // --menu-active-bg: rgba(60, 56, 54, 0.11)
        menu_divider: rgba(0x3c38361a),           // --menu-divider: rgba(60, 56, 54, 0.1)
        lifecycle_active_ink: rgba(0x076678ff),   // --lifecycle-active-ink: #076678
        lifecycle_on_hold_ink: rgba(0xb57614ff),  // --lifecycle-on-hold-ink: #b57614
        lifecycle_complete_ink: rgba(0x79740eff), // --lifecycle-complete-ink: #79740e
        lifecycle_dropped_ink: rgba(0x7c6f64ff),  // --lifecycle-dropped-ink: #7c6f64
    }
}

fn catppuccin_dark() -> ThemeTokens {
    ThemeTokens {
        bg_deep: rgba(0x11111bff),                      // --bg-deep: #11111b
        bg_page: rgba(0x1e1e2eff),                      // --bg-page: #1e1e2e
        bg_session_list: rgba(0x181825ff),              // --bg-session-list: #181825
        bg_session_hover: rgba(0x27273aff),             // --bg-session-hover: #27273a
        bg_session_detail: rgba(0x1a1a28ff),            // --bg-session-detail: #1a1a28
        bg_card: rgba(0x242438ff),                      // --bg-card: #242438
        bg_raised: rgba(0x313244ff),                    // --bg-raised: #313244
        bg_hover: rgba(0x45475aff),                     // --bg-hover: #45475a
        border_hairline: rgba(0xcdd6f421), // --border-hairline: rgba(205, 214, 244, 0.13)
        border_strong: rgba(0xcdd6f445),   // --border-strong: rgba(205, 214, 244, 0.27)
        card_last_border: rgba(0xcdd6f457), // --card-last-border: rgba(205, 214, 244, 0.34)
        focus_ring: rgba(0xcba6f77a),      // --focus-ring: rgba(203, 166, 247, 0.48)
        text_primary: rgba(0xcdd6f4ff),    // --text-primary: #cdd6f4
        text_secondary: rgba(0xbac2deff),  // --text-secondary: #bac2de
        text_muted: rgba(0xa6adc8ff),      // --text-muted: #a6adc8
        btn_primary_bg: rgba(0xcba6f7ff),  // --btn-primary-bg: #cba6f7
        btn_primary_hover: rgba(0xd8bbfaff), // --btn-primary-hover: #d8bbfa
        btn_primary_ink: rgba(0x11111bff), // --btn-primary-ink: #11111b
        btn_primary_highlight: rgba(0xffffff38), // --btn-primary-highlight: rgba(255, 255, 255, 0.22)
        chip_active_count: rgba(0x45475aff),     // --chip-active-count: #45475a
        accent_primary: rgba(0xcba6f7ff),        // --accent-primary: #cba6f7
        accent_amber: rgba(0xfab387ff),          // --accent-amber: #fab387
        accent_amber_ink: rgba(0xf9e2afff),      // --accent-amber-ink: #f9e2af
        accent_amber_surface: rgba(0x332920ff),  // --accent-amber-surface: #332920
        accent_amber_hover: rgba(0x413428ff),    // --accent-amber-hover: #413428
        accent_amber_border: rgba(0xf9e2af75),   // --accent-amber-border: rgba(249, 226, 175, 0.46)
        accent_amber_border_hover: rgba(0xf9e2afb2), // --accent-amber-border-hover: rgba(249, 226, 175, 0.7)
        option_check_ink: rgba(0x11111bff),          // --option-check-ink: #11111b
        status_positive: rgba(0xa6e3a1ff),           // --status-positive: #a6e3a1
        status_positive_ink: rgba(0xb9ebc0ff),       // --status-positive-ink: #b9ebc0
        status_positive_surface: rgba(0x1e322aff),   // --status-positive-surface: #1e322a
        status_positive_hover: rgba(0x264035ff),     // --status-positive-hover: #264035
        status_positive_border: rgba(0xa6e3a170), // --status-positive-border: rgba(166, 227, 161, 0.44)
        status_positive_border_hover: rgba(0xa6e3a1ad), // --status-positive-border-hover: rgba(166, 227, 161, 0.68)
        status_negative: rgba(0xf38ba8ff),              // --status-negative: #f38ba8
        status_negative_ink: rgba(0xf8b4c7ff),          // --status-negative-ink: #f8b4c7
        status_negative_surface: rgba(0xf38ba829), // --status-negative-surface: rgba(243, 139, 168, 0.16)
        status_negative_border: rgba(0xf38ba87a), // --status-negative-border: rgba(243, 139, 168, 0.48)
        msg_user_bg: rgba(0x2f2c46ff),            // --msg-user-bg: #2f2c46
        msg_user_border: rgba(0xcba6f757),        // --msg-user-border: rgba(203, 166, 247, 0.34)
        msg_user_ink: rgba(0xcdd6f4ff),           // --msg-user-ink: #cdd6f4
        code_inline_ink: rgba(0xf9e2afff),        // --code-inline-ink: #f9e2af
        link_ink: rgba(0x89b4faff),               // --link-ink: #89b4fa
        link_underline: rgba(0x89b4fa8c),         // --link-underline: rgba(137, 180, 250, 0.55)
        diff_add_bg: rgba(0xa6e3a11c),            // --diff-add-bg: rgba(166, 227, 161, 0.11)
        diff_add_gutter_bg: rgba(0xa6e3a133),     // --diff-add-gutter-bg: rgba(166, 227, 161, 0.2)
        diff_add_ink: rgba(0xa6e3a1ff),           // --diff-add-ink: #a6e3a1
        diff_del_bg: rgba(0xf38ba81f),            // --diff-del-bg: rgba(243, 139, 168, 0.12)
        diff_del_gutter_bg: rgba(0xf38ba836),     // --diff-del-gutter-bg: rgba(243, 139, 168, 0.21)
        diff_del_ink: rgba(0xf38ba8ff),           // --diff-del-ink: #f38ba8
        diff_hunk_bg: rgba(0x89b4fa1c),           // --diff-hunk-bg: rgba(137, 180, 250, 0.11)
        diff_hunk_ink: rgba(0x89b4faff),          // --diff-hunk-ink: #89b4fa
        diff_renamed_ink: rgba(0xf9e2afff),       // --diff-renamed-ink: #f9e2af
        menu_bg: rgba(0x252539ff), // --menu-bg: color-mix(in srgb, var(--bg-card) 92%, var(--bg-raised))
        menu_border: rgba(0xcdd6f421), // --menu-border: rgba(205, 214, 244, 0.13)
        menu_hover_bg: rgba(0xcdd6f414), // --menu-hover-bg: rgba(205, 214, 244, 0.08)
        menu_active_bg: rgba(0xcdd6f41f), // --menu-active-bg: rgba(205, 214, 244, 0.12)
        menu_divider: rgba(0xcdd6f417), // --menu-divider: rgba(205, 214, 244, 0.09)
        lifecycle_active_ink: rgba(0x89b4faff), // --lifecycle-active-ink: #89b4fa
        lifecycle_on_hold_ink: rgba(0xf9e2afff), // --lifecycle-on-hold-ink: #f9e2af
        lifecycle_complete_ink: rgba(0xa6e3a1ff), // --lifecycle-complete-ink: #a6e3a1
        lifecycle_dropped_ink: rgba(0x9399b2ff), // --lifecycle-dropped-ink: #9399b2
    }
}

fn catppuccin_light() -> ThemeTokens {
    ThemeTokens {
        bg_deep: rgba(0xdce0e8ff),                      // --bg-deep: #dce0e8
        bg_page: rgba(0xeff1f5ff),                      // --bg-page: #eff1f5
        bg_session_list: rgba(0xe6e9efff),              // --bg-session-list: #e6e9ef
        bg_session_hover: rgba(0xd8dde7ff),             // --bg-session-hover: #d8dde7
        bg_session_detail: rgba(0xf7f8fbff),            // --bg-session-detail: #f7f8fb
        bg_card: rgba(0xffffffff),                      // --bg-card: #ffffff
        bg_raised: rgba(0xe6e9efff),                    // --bg-raised: #e6e9ef
        bg_hover: rgba(0xccd0daff),                     // --bg-hover: #ccd0da
        border_hairline: rgba(0x4c4f6924), // --border-hairline: rgba(76, 79, 105, 0.14)
        border_strong: rgba(0x4c4f6947),   // --border-strong: rgba(76, 79, 105, 0.28)
        card_last_border: rgba(0x4c4f695c), // --card-last-border: rgba(76, 79, 105, 0.36)
        focus_ring: rgba(0x8839ef66),      // --focus-ring: rgba(136, 57, 239, 0.4)
        text_primary: rgba(0x4c4f69ff),    // --text-primary: #4c4f69
        text_secondary: rgba(0x5c5f77ff),  // --text-secondary: #5c5f77
        text_muted: rgba(0x5c5f77ff),      // --text-muted: #5c5f77
        btn_primary_bg: rgba(0x8839efff),  // --btn-primary-bg: #8839ef
        btn_primary_hover: rgba(0x7228d8ff), // --btn-primary-hover: #7228d8
        btn_primary_ink: rgba(0xffffffff), // --btn-primary-ink: #ffffff
        btn_primary_highlight: rgba(0xffffff29), // --btn-primary-highlight: rgba(255, 255, 255, 0.16)
        chip_active_count: rgba(0xbcc0ccff),     // --chip-active-count: #bcc0cc
        accent_primary: rgba(0x8839efff),        // --accent-primary: #8839ef
        accent_amber: rgba(0xdf8e1dff),          // --accent-amber: #df8e1d
        accent_amber_ink: rgba(0x9c5e08ff),      // --accent-amber-ink: #9c5e08
        accent_amber_surface: rgba(0xfdf4e3ff),  // --accent-amber-surface: #fdf4e3
        accent_amber_hover: rgba(0xf9e7c6ff),    // --accent-amber-hover: #f9e7c6
        accent_amber_border: rgba(0xdf8e1d73),   // --accent-amber-border: rgba(223, 142, 29, 0.45)
        accent_amber_border_hover: rgba(0xdf8e1db8), // --accent-amber-border-hover: rgba(223, 142, 29, 0.72)
        option_check_ink: rgba(0xffffffff),          // --option-check-ink: #ffffff
        status_positive: rgba(0x40a02bff),           // --status-positive: #40a02b
        status_positive_ink: rgba(0x2d7a1dff),       // --status-positive-ink: #2d7a1d
        status_positive_surface: rgba(0xeaf6e7ff),   // --status-positive-surface: #eaf6e7
        status_positive_hover: rgba(0xd7eed2ff),     // --status-positive-hover: #d7eed2
        status_positive_border: rgba(0x40a02b6b), // --status-positive-border: rgba(64, 160, 43, 0.42)
        status_positive_border_hover: rgba(0x40a02bad), // --status-positive-border-hover: rgba(64, 160, 43, 0.68)
        status_negative: rgba(0xd20f39ff),              // --status-negative: #d20f39
        status_negative_ink: rgba(0xa20a2bff),          // --status-negative-ink: #a20a2b
        status_negative_surface: rgba(0xfce9edff),      // --status-negative-surface: #fce9ed
        status_negative_border: rgba(0xd20f396b), // --status-negative-border: rgba(210, 15, 57, 0.42)
        msg_user_bg: rgba(0xf1e9fcff),            // --msg-user-bg: #f1e9fc
        msg_user_border: rgba(0x8839ef47),        // --msg-user-border: rgba(136, 57, 239, 0.28)
        msg_user_ink: rgba(0x4c4f69ff),           // --msg-user-ink: #4c4f69
        code_inline_ink: rgba(0xc44900ff),        // --code-inline-ink: #c44900
        link_ink: rgba(0x1e66f5ff),               // --link-ink: #1e66f5
        link_underline: rgba(0x1e66f573),         // --link-underline: rgba(30, 102, 245, 0.45)
        diff_add_bg: rgba(0xeaf6e7ff),            // --diff-add-bg: #eaf6e7
        diff_add_gutter_bg: rgba(0xd4ecd0ff),     // --diff-add-gutter-bg: #d4ecd0
        diff_add_ink: rgba(0x2d7a1dff),           // --diff-add-ink: #2d7a1d
        diff_del_bg: rgba(0xfce9edff),            // --diff-del-bg: #fce9ed
        diff_del_gutter_bg: rgba(0xf7cfd9ff),     // --diff-del-gutter-bg: #f7cfd9
        diff_del_ink: rgba(0xa20a2bff),           // --diff-del-ink: #a20a2b
        diff_hunk_bg: rgba(0xe7f0feff),           // --diff-hunk-bg: #e7f0fe
        diff_hunk_ink: rgba(0x1752c7ff),          // --diff-hunk-ink: #1752c7
        diff_renamed_ink: rgba(0xdf8e1dff),       // --diff-renamed-ink: #df8e1d
        menu_bg: rgba(0xfffffff2),                // --menu-bg: rgba(255, 255, 255, 0.95)
        menu_border: rgba(0x4c4f691c),            // --menu-border: rgba(76, 79, 105, 0.11)
        menu_hover_bg: rgba(0x4c4f690f),          // --menu-hover-bg: rgba(76, 79, 105, 0.06)
        menu_active_bg: rgba(0x4c4f6918),         // --menu-active-bg: rgba(76, 79, 105, 0.095)
        menu_divider: rgba(0x4c4f6914),           // --menu-divider: rgba(76, 79, 105, 0.08)
        lifecycle_active_ink: rgba(0x1e66f5ff),   // --lifecycle-active-ink: #1e66f5
        lifecycle_on_hold_ink: rgba(0xb56d08ff),  // --lifecycle-on-hold-ink: #b56d08
        lifecycle_complete_ink: rgba(0x40a02bff), // --lifecycle-complete-ink: #40a02b
        lifecycle_dropped_ink: rgba(0x7c7f93ff),  // --lifecycle-dropped-ink: #7c7f93
    }
}

fn rose_pine_dark() -> ThemeTokens {
    ThemeTokens {
        bg_deep: rgba(0x12101aff),                      // --bg-deep: #12101a
        bg_page: rgba(0x191724ff),                      // --bg-page: #191724
        bg_session_list: rgba(0x1c1a29ff),              // --bg-session-list: #1c1a29
        bg_session_hover: rgba(0x2a2640ff),             // --bg-session-hover: #2a2640
        bg_session_detail: rgba(0x171522ff),            // --bg-session-detail: #171522
        bg_card: rgba(0x1f1d2eff),                      // --bg-card: #1f1d2e
        bg_raised: rgba(0x26233aff),                    // --bg-raised: #26233a
        bg_hover: rgba(0x332f4dff),                     // --bg-hover: #332f4d
        border_hairline: rgba(0xe0def421), // --border-hairline: rgba(224, 222, 244, 0.13)
        border_strong: rgba(0xe0def445),   // --border-strong: rgba(224, 222, 244, 0.27)
        card_last_border: rgba(0xe0def457), // --card-last-border: rgba(224, 222, 244, 0.34)
        focus_ring: rgba(0xebbcba7a),      // --focus-ring: rgba(235, 188, 186, 0.48)
        text_primary: rgba(0xe0def4ff),    // --text-primary: #e0def4
        text_secondary: rgba(0xc4c1dcff),  // --text-secondary: #c4c1dc
        text_muted: rgba(0x908caaff),      // --text-muted: #908caa
        btn_primary_bg: rgba(0xebbcbaff),  // --btn-primary-bg: #ebbcba
        btn_primary_hover: rgba(0xf3ceccff), // --btn-primary-hover: #f3cecc
        btn_primary_ink: rgba(0x191724ff), // --btn-primary-ink: #191724
        btn_primary_highlight: rgba(0xffffff38), // --btn-primary-highlight: rgba(255, 255, 255, 0.22)
        chip_active_count: rgba(0x403d52ff),     // --chip-active-count: #403d52
        accent_primary: rgba(0xebbcbaff),        // --accent-primary: #ebbcba
        accent_amber: rgba(0xf6c177ff),          // --accent-amber: #f6c177
        accent_amber_ink: rgba(0xf8d29cff),      // --accent-amber-ink: #f8d29c
        accent_amber_surface: rgba(0x2e251eff),  // --accent-amber-surface: #2e251e
        accent_amber_hover: rgba(0x3b2f26ff),    // --accent-amber-hover: #3b2f26
        accent_amber_border: rgba(0xf6c1777a),   // --accent-amber-border: rgba(246, 193, 119, 0.48)
        accent_amber_border_hover: rgba(0xf6c177b8), // --accent-amber-border-hover: rgba(246, 193, 119, 0.72)
        option_check_ink: rgba(0x191724ff),          // --option-check-ink: #191724
        status_positive: rgba(0x9ccfd8ff),           // --status-positive: #9ccfd8
        status_positive_ink: rgba(0xbce0e6ff),       // --status-positive-ink: #bce0e6
        status_positive_surface: rgba(0x1b2a33ff),   // --status-positive-surface: #1b2a33
        status_positive_hover: rgba(0x233742ff),     // --status-positive-hover: #233742
        status_positive_border: rgba(0x9ccfd870), // --status-positive-border: rgba(156, 207, 216, 0.44)
        status_positive_border_hover: rgba(0x9ccfd8ad), // --status-positive-border-hover: rgba(156, 207, 216, 0.68)
        status_negative: rgba(0xeb6f92ff),              // --status-negative: #eb6f92
        status_negative_ink: rgba(0xf4a4bbff),          // --status-negative-ink: #f4a4bb
        status_negative_surface: rgba(0xeb6f9229), // --status-negative-surface: rgba(235, 111, 146, 0.16)
        status_negative_border: rgba(0xeb6f927a), // --status-negative-border: rgba(235, 111, 146, 0.48)
        msg_user_bg: rgba(0x2a2640ff),            // --msg-user-bg: #2a2640
        msg_user_border: rgba(0xebbcba57),        // --msg-user-border: rgba(235, 188, 186, 0.34)
        msg_user_ink: rgba(0xe0def4ff),           // --msg-user-ink: #e0def4
        code_inline_ink: rgba(0xf6c177ff),        // --code-inline-ink: #f6c177
        link_ink: rgba(0xc4a7e7ff),               // --link-ink: #c4a7e7
        link_underline: rgba(0xc4a7e78c),         // --link-underline: rgba(196, 167, 231, 0.55)
        diff_add_bg: rgba(0x9ccfd81c),            // --diff-add-bg: rgba(156, 207, 216, 0.11)
        diff_add_gutter_bg: rgba(0x9ccfd833),     // --diff-add-gutter-bg: rgba(156, 207, 216, 0.2)
        diff_add_ink: rgba(0x9ccfd8ff),           // --diff-add-ink: #9ccfd8
        diff_del_bg: rgba(0xeb6f921f),            // --diff-del-bg: rgba(235, 111, 146, 0.12)
        diff_del_gutter_bg: rgba(0xeb6f9238),     // --diff-del-gutter-bg: rgba(235, 111, 146, 0.22)
        diff_del_ink: rgba(0xf4a4bbff),           // --diff-del-ink: #f4a4bb
        diff_hunk_bg: rgba(0xc4a7e71f),           // --diff-hunk-bg: rgba(196, 167, 231, 0.12)
        diff_hunk_ink: rgba(0xc4a7e7ff),          // --diff-hunk-ink: #c4a7e7
        diff_renamed_ink: rgba(0xf6c177ff),       // --diff-renamed-ink: #f6c177
        menu_bg: rgba(0x201d2fff), // --menu-bg: color-mix(in srgb, var(--bg-card) 92%, var(--bg-raised))
        menu_border: rgba(0xe0def421), // --menu-border: rgba(224, 222, 244, 0.13)
        menu_hover_bg: rgba(0xe0def414), // --menu-hover-bg: rgba(224, 222, 244, 0.08)
        menu_active_bg: rgba(0xe0def41f), // --menu-active-bg: rgba(224, 222, 244, 0.12)
        menu_divider: rgba(0xe0def417), // --menu-divider: rgba(224, 222, 244, 0.09)
        lifecycle_active_ink: rgba(0xc4a7e7ff), // --lifecycle-active-ink: #c4a7e7
        lifecycle_on_hold_ink: rgba(0xf6c177ff), // --lifecycle-on-hold-ink: #f6c177
        lifecycle_complete_ink: rgba(0x9ccfd8ff), // --lifecycle-complete-ink: #9ccfd8
        lifecycle_dropped_ink: rgba(0x908caaff), // --lifecycle-dropped-ink: #908caa
    }
}

fn rose_pine_light() -> ThemeTokens {
    ThemeTokens {
        bg_deep: rgba(0xf2e9e1ff),                      // --bg-deep: #f2e9e1
        bg_page: rgba(0xfaf4edff),                      // --bg-page: #faf4ed
        bg_session_list: rgba(0xf5eee6ff),              // --bg-session-list: #f5eee6
        bg_session_hover: rgba(0xe7dcd0ff),             // --bg-session-hover: #e7dcd0
        bg_session_detail: rgba(0xfffaf3ff),            // --bg-session-detail: #fffaf3
        bg_card: rgba(0xfffaf3ff),                      // --bg-card: #fffaf3
        bg_raised: rgba(0xf2e9e1ff),                    // --bg-raised: #f2e9e1
        bg_hover: rgba(0xe7ddd4ff),                     // --bg-hover: #e7ddd4
        border_hairline: rgba(0x57527924), // --border-hairline: rgba(87, 82, 121, 0.14)
        border_strong: rgba(0x57527947),   // --border-strong: rgba(87, 82, 121, 0.28)
        card_last_border: rgba(0x5752795c), // --card-last-border: rgba(87, 82, 121, 0.36)
        focus_ring: rgba(0xd7827e70),      // --focus-ring: rgba(215, 130, 126, 0.44)
        text_primary: rgba(0x575279ff),    // --text-primary: #575279
        text_secondary: rgba(0x625c84ff),  // --text-secondary: #625c84
        text_muted: rgba(0x656082ff),      // --text-muted: #656082
        btn_primary_bg: rgba(0x575279ff),  // --btn-primary-bg: #575279
        btn_primary_hover: rgba(0x464164ff), // --btn-primary-hover: #464164
        btn_primary_ink: rgba(0xfffaf3ff), // --btn-primary-ink: #fffaf3
        btn_primary_highlight: rgba(0xfffaf324), // --btn-primary-highlight: rgba(255, 250, 243, 0.14)
        chip_active_count: rgba(0xdfdad9ff),     // --chip-active-count: #dfdad9
        accent_primary: rgba(0xb85a58ff),        // --accent-primary: #b85a58
        accent_amber: rgba(0xea9d34ff),          // --accent-amber: #ea9d34
        accent_amber_ink: rgba(0xa66710ff),      // --accent-amber-ink: #a66710
        accent_amber_surface: rgba(0xfbf0dcff),  // --accent-amber-surface: #fbf0dc
        accent_amber_hover: rgba(0xf5e2c0ff),    // --accent-amber-hover: #f5e2c0
        accent_amber_border: rgba(0xea9d3473),   // --accent-amber-border: rgba(234, 157, 52, 0.45)
        accent_amber_border_hover: rgba(0xea9d34b8), // --accent-amber-border-hover: rgba(234, 157, 52, 0.72)
        option_check_ink: rgba(0xfffaf3ff),          // --option-check-ink: #fffaf3
        status_positive: rgba(0x286983ff),           // --status-positive: #286983
        status_positive_ink: rgba(0x1f5368ff),       // --status-positive-ink: #1f5368
        status_positive_surface: rgba(0xe6f0f3ff),   // --status-positive-surface: #e6f0f3
        status_positive_hover: rgba(0xd4e5eaff),     // --status-positive-hover: #d4e5ea
        status_positive_border: rgba(0x28698366), // --status-positive-border: rgba(40, 105, 131, 0.4)
        status_positive_border_hover: rgba(0x286983a8), // --status-positive-border-hover: rgba(40, 105, 131, 0.66)
        status_negative: rgba(0xb4637aff),              // --status-negative: #b4637a
        status_negative_ink: rgba(0x8e465bff),          // --status-negative-ink: #8e465b
        status_negative_surface: rgba(0xf7e7ecff),      // --status-negative-surface: #f7e7ec
        status_negative_border: rgba(0xb4637a6b), // --status-negative-border: rgba(180, 99, 122, 0.42)
        msg_user_bg: rgba(0xf6e7e3ff),            // --msg-user-bg: #f6e7e3
        msg_user_border: rgba(0xb85a5857),        // --msg-user-border: rgba(184, 90, 88, 0.34)
        msg_user_ink: rgba(0x575279ff),           // --msg-user-ink: #575279
        code_inline_ink: rgba(0x9c4762ff),        // --code-inline-ink: #9c4762
        link_ink: rgba(0x715b8cff),               // --link-ink: #715b8c
        link_underline: rgba(0x715b8c7a),         // --link-underline: rgba(113, 91, 140, 0.48)
        diff_add_bg: rgba(0xe6f0f3ff),            // --diff-add-bg: #e6f0f3
        diff_add_gutter_bg: rgba(0xd1e3e9ff),     // --diff-add-gutter-bg: #d1e3e9
        diff_add_ink: rgba(0x1f5368ff),           // --diff-add-ink: #1f5368
        diff_del_bg: rgba(0xf7e7ecff),            // --diff-del-bg: #f7e7ec
        diff_del_gutter_bg: rgba(0xedd1daff),     // --diff-del-gutter-bg: #edd1da
        diff_del_ink: rgba(0x8e465bff),           // --diff-del-ink: #8e465b
        diff_hunk_bg: rgba(0xefeaf5ff),           // --diff-hunk-bg: #efeaf5
        diff_hunk_ink: rgba(0x725c8fff),          // --diff-hunk-ink: #725c8f
        diff_renamed_ink: rgba(0xb87416ff),       // --diff-renamed-ink: #b87416
        menu_bg: rgba(0xfffaf3f5),                // --menu-bg: rgba(255, 250, 243, 0.96)
        menu_border: rgba(0x5752791f),            // --menu-border: rgba(87, 82, 121, 0.12)
        menu_hover_bg: rgba(0x5752790f),          // --menu-hover-bg: rgba(87, 82, 121, 0.06)
        menu_active_bg: rgba(0x5752791a),         // --menu-active-bg: rgba(87, 82, 121, 0.1)
        menu_divider: rgba(0x57527917),           // --menu-divider: rgba(87, 82, 121, 0.09)
        lifecycle_active_ink: rgba(0x715b8cff),   // --lifecycle-active-ink: #715b8c
        lifecycle_on_hold_ink: rgba(0xa8670aff),  // --lifecycle-on-hold-ink: #a8670a
        lifecycle_complete_ink: rgba(0x286983ff), // --lifecycle-complete-ink: #286983
        lifecycle_dropped_ink: rgba(0x656082ff),  // --lifecycle-dropped-ink: #656082
    }
}

fn tokyo_night_dark() -> ThemeTokens {
    ThemeTokens {
        bg_deep: rgba(0x16161eff),                      // --bg-deep: #16161e
        bg_page: rgba(0x1a1b26ff),                      // --bg-page: #1a1b26
        bg_session_list: rgba(0x181924ff),              // --bg-session-list: #181924
        bg_session_hover: rgba(0x24293dff),             // --bg-session-hover: #24293d
        bg_session_detail: rgba(0x171822ff),            // --bg-session-detail: #171822
        bg_card: rgba(0x24283bff),                      // --bg-card: #24283b
        bg_raised: rgba(0x292e42ff),                    // --bg-raised: #292e42
        bg_hover: rgba(0x363d59ff),                     // --bg-hover: #363d59
        border_hairline: rgba(0xc0caf521), // --border-hairline: rgba(192, 202, 245, 0.13)
        border_strong: rgba(0xc0caf545),   // --border-strong: rgba(192, 202, 245, 0.27)
        card_last_border: rgba(0xc0caf557), // --card-last-border: rgba(192, 202, 245, 0.34)
        focus_ring: rgba(0x7aa2f77a),      // --focus-ring: rgba(122, 162, 247, 0.48)
        text_primary: rgba(0xc0caf5ff),    // --text-primary: #c0caf5
        text_secondary: rgba(0xa9b1d6ff),  // --text-secondary: #a9b1d6
        text_muted: rgba(0x949bbfff),      // --text-muted: #949bbf
        btn_primary_bg: rgba(0x7aa2f7ff),  // --btn-primary-bg: #7aa2f7
        btn_primary_hover: rgba(0x96b6faff), // --btn-primary-hover: #96b6fa
        btn_primary_ink: rgba(0x16161eff), // --btn-primary-ink: #16161e
        btn_primary_highlight: rgba(0xffffff38), // --btn-primary-highlight: rgba(255, 255, 255, 0.22)
        chip_active_count: rgba(0x3b4261ff),     // --chip-active-count: #3b4261
        accent_primary: rgba(0x7aa2f7ff),        // --accent-primary: #7aa2f7
        accent_amber: rgba(0xe0af68ff),          // --accent-amber: #e0af68
        accent_amber_ink: rgba(0xf0c98dff),      // --accent-amber-ink: #f0c98d
        accent_amber_surface: rgba(0x2d261aff),  // --accent-amber-surface: #2d261a
        accent_amber_hover: rgba(0x3a3121ff),    // --accent-amber-hover: #3a3121
        accent_amber_border: rgba(0xe0af687a),   // --accent-amber-border: rgba(224, 175, 104, 0.48)
        accent_amber_border_hover: rgba(0xe0af68b8), // --accent-amber-border-hover: rgba(224, 175, 104, 0.72)
        option_check_ink: rgba(0x16161eff),          // --option-check-ink: #16161e
        status_positive: rgba(0x9ece6aff),           // --status-positive: #9ece6a
        status_positive_ink: rgba(0xb7de8dff),       // --status-positive-ink: #b7de8d
        status_positive_surface: rgba(0x1d2b1fff),   // --status-positive-surface: #1d2b1f
        status_positive_hover: rgba(0x263928ff),     // --status-positive-hover: #263928
        status_positive_border: rgba(0x9ece6a70), // --status-positive-border: rgba(158, 206, 106, 0.44)
        status_positive_border_hover: rgba(0x9ece6aad), // --status-positive-border-hover: rgba(158, 206, 106, 0.68)
        status_negative: rgba(0xf7768eff),              // --status-negative: #f7768e
        status_negative_ink: rgba(0xfba3b4ff),          // --status-negative-ink: #fba3b4
        status_negative_surface: rgba(0xf7768e29), // --status-negative-surface: rgba(247, 118, 142, 0.16)
        status_negative_border: rgba(0xf7768e7a), // --status-negative-border: rgba(247, 118, 142, 0.48)
        msg_user_bg: rgba(0x293252ff),            // --msg-user-bg: #293252
        msg_user_border: rgba(0x7aa2f757),        // --msg-user-border: rgba(122, 162, 247, 0.34)
        msg_user_ink: rgba(0xc0caf5ff),           // --msg-user-ink: #c0caf5
        code_inline_ink: rgba(0xe0af68ff),        // --code-inline-ink: #e0af68
        link_ink: rgba(0x7dcfffff),               // --link-ink: #7dcfff
        link_underline: rgba(0x7dcfff8c),         // --link-underline: rgba(125, 207, 255, 0.55)
        diff_add_bg: rgba(0x9ece6a1c),            // --diff-add-bg: rgba(158, 206, 106, 0.11)
        diff_add_gutter_bg: rgba(0x9ece6a33),     // --diff-add-gutter-bg: rgba(158, 206, 106, 0.2)
        diff_add_ink: rgba(0x9ece6aff),           // --diff-add-ink: #9ece6a
        diff_del_bg: rgba(0xf7768e1f),            // --diff-del-bg: rgba(247, 118, 142, 0.12)
        diff_del_gutter_bg: rgba(0xf7768e36),     // --diff-del-gutter-bg: rgba(247, 118, 142, 0.21)
        diff_del_ink: rgba(0xfba3b4ff),           // --diff-del-ink: #fba3b4
        diff_hunk_bg: rgba(0x7aa2f71f),           // --diff-hunk-bg: rgba(122, 162, 247, 0.12)
        diff_hunk_ink: rgba(0x7aa2f7ff),          // --diff-hunk-ink: #7aa2f7
        diff_renamed_ink: rgba(0xe0af68ff),       // --diff-renamed-ink: #e0af68
        menu_bg: rgba(0x24283cff), // --menu-bg: color-mix(in srgb, var(--bg-card) 92%, var(--bg-raised))
        menu_border: rgba(0xc0caf521), // --menu-border: rgba(192, 202, 245, 0.13)
        menu_hover_bg: rgba(0xc0caf514), // --menu-hover-bg: rgba(192, 202, 245, 0.08)
        menu_active_bg: rgba(0xc0caf51f), // --menu-active-bg: rgba(192, 202, 245, 0.12)
        menu_divider: rgba(0xc0caf517), // --menu-divider: rgba(192, 202, 245, 0.09)
        lifecycle_active_ink: rgba(0x7aa2f7ff), // --lifecycle-active-ink: #7aa2f7
        lifecycle_on_hold_ink: rgba(0xe0af68ff), // --lifecycle-on-hold-ink: #e0af68
        lifecycle_complete_ink: rgba(0x9ece6aff), // --lifecycle-complete-ink: #9ece6a
        lifecycle_dropped_ink: rgba(0x949bbfff), // --lifecycle-dropped-ink: #949bbf
    }
}

fn tokyo_night_light() -> ThemeTokens {
    ThemeTokens {
        bg_deep: rgba(0xd5d6dbff),                      // --bg-deep: #d5d6db
        bg_page: rgba(0xe1e2e7ff),                      // --bg-page: #e1e2e7
        bg_session_list: rgba(0xdcdee4ff),              // --bg-session-list: #dcdee4
        bg_session_hover: rgba(0xcad0e0ff),             // --bg-session-hover: #cad0e0
        bg_session_detail: rgba(0xeef0f5ff),            // --bg-session-detail: #eef0f5
        bg_card: rgba(0xf0f1f5ff),                      // --bg-card: #f0f1f5
        bg_raised: rgba(0xd8dae2ff),                    // --bg-raised: #d8dae2
        bg_hover: rgba(0xc4c8daff),                     // --bg-hover: #c4c8da
        border_hairline: rgba(0x3760bf29), // --border-hairline: rgba(55, 96, 191, 0.16)
        border_strong: rgba(0x3760bf52),   // --border-strong: rgba(55, 96, 191, 0.32)
        card_last_border: rgba(0x3760bf61), // --card-last-border: rgba(55, 96, 191, 0.38)
        focus_ring: rgba(0x2e7de96b),      // --focus-ring: rgba(46, 125, 233, 0.42)
        text_primary: rgba(0x2b4a96ff),    // --text-primary: #2b4a96
        text_secondary: rgba(0x3f4b6eff),  // --text-secondary: #3f4b6e
        text_muted: rgba(0x49588fff),      // --text-muted: #49588f
        btn_primary_bg: rgba(0x2268ccff),  // --btn-primary-bg: #2268cc
        btn_primary_hover: rgba(0x1a55adff), // --btn-primary-hover: #1a55ad
        btn_primary_ink: rgba(0xffffffff), // --btn-primary-ink: #ffffff
        btn_primary_highlight: rgba(0xffffff29), // --btn-primary-highlight: rgba(255, 255, 255, 0.16)
        chip_active_count: rgba(0xb7c1e3ff),     // --chip-active-count: #b7c1e3
        accent_primary: rgba(0x2268ccff),        // --accent-primary: #2268cc
        accent_amber: rgba(0x8c6c3eff),          // --accent-amber: #8c6c3e
        accent_amber_ink: rgba(0x6e522bff),      // --accent-amber-ink: #6e522b
        accent_amber_surface: rgba(0xf2eadfff),  // --accent-amber-surface: #f2eadf
        accent_amber_hover: rgba(0xe7dac8ff),    // --accent-amber-hover: #e7dac8
        accent_amber_border: rgba(0x8c6c3e6b),   // --accent-amber-border: rgba(140, 108, 62, 0.42)
        accent_amber_border_hover: rgba(0x8c6c3ead), // --accent-amber-border-hover: rgba(140, 108, 62, 0.68)
        option_check_ink: rgba(0xffffffff),          // --option-check-ink: #ffffff
        status_positive: rgba(0x587539ff),           // --status-positive: #587539
        status_positive_ink: rgba(0x415828ff),       // --status-positive-ink: #415828
        status_positive_surface: rgba(0xe4ecdcff),   // --status-positive-surface: #e4ecdc
        status_positive_hover: rgba(0xd4e0c7ff),     // --status-positive-hover: #d4e0c7
        status_positive_border: rgba(0x5875396b), // --status-positive-border: rgba(88, 117, 57, 0.42)
        status_positive_border_hover: rgba(0x587539ad), // --status-positive-border-hover: rgba(88, 117, 57, 0.68)
        status_negative: rgba(0xf52a65ff),              // --status-negative: #f52a65
        status_negative_ink: rgba(0xbd1849ff),          // --status-negative-ink: #bd1849
        status_negative_surface: rgba(0xf8dfe7ff),      // --status-negative-surface: #f8dfe7
        status_negative_border: rgba(0xf52a6566), // --status-negative-border: rgba(245, 42, 101, 0.4)
        msg_user_bg: rgba(0xd9e3f7ff),            // --msg-user-bg: #d9e3f7
        msg_user_border: rgba(0x2e7de94c),        // --msg-user-border: rgba(46, 125, 233, 0.3)
        msg_user_ink: rgba(0x27448aff),           // --msg-user-ink: #27448a
        code_inline_ink: rgba(0x9c4e00ff),        // --code-inline-ink: #9c4e00
        link_ink: rgba(0x007197ff),               // --link-ink: #007197
        link_underline: rgba(0x00719773),         // --link-underline: rgba(0, 113, 151, 0.45)
        diff_add_bg: rgba(0xe4ecdcff),            // --diff-add-bg: #e4ecdc
        diff_add_gutter_bg: rgba(0xd0dec2ff),     // --diff-add-gutter-bg: #d0dec2
        diff_add_ink: rgba(0x415828ff),           // --diff-add-ink: #415828
        diff_del_bg: rgba(0xf8dfe7ff),            // --diff-del-bg: #f8dfe7
        diff_del_gutter_bg: rgba(0xf1c4d3ff),     // --diff-del-gutter-bg: #f1c4d3
        diff_del_ink: rgba(0xbd1849ff),           // --diff-del-ink: #bd1849
        diff_hunk_bg: rgba(0xdce6f9ff),           // --diff-hunk-bg: #dce6f9
        diff_hunk_ink: rgba(0x1d5ab8ff),          // --diff-hunk-ink: #1d5ab8
        diff_renamed_ink: rgba(0x8c6c3eff),       // --diff-renamed-ink: #8c6c3e
        menu_bg: rgba(0xf0f1f5f5),                // --menu-bg: rgba(240, 241, 245, 0.96)
        menu_border: rgba(0x3760bf24),            // --menu-border: rgba(55, 96, 191, 0.14)
        menu_hover_bg: rgba(0x3760bf12),          // --menu-hover-bg: rgba(55, 96, 191, 0.07)
        menu_active_bg: rgba(0x3760bf1c),         // --menu-active-bg: rgba(55, 96, 191, 0.11)
        menu_divider: rgba(0x3760bf1a),           // --menu-divider: rgba(55, 96, 191, 0.1)
        lifecycle_active_ink: rgba(0x2268ccff),   // --lifecycle-active-ink: #2268cc
        lifecycle_on_hold_ink: rgba(0x7d5f35ff),  // --lifecycle-on-hold-ink: #7d5f35
        lifecycle_complete_ink: rgba(0x4b6530ff), // --lifecycle-complete-ink: #4b6530
        lifecycle_dropped_ink: rgba(0x49588fff),  // --lifecycle-dropped-ink: #49588f
    }
}

fn nord_dark() -> ThemeTokens {
    ThemeTokens {
        bg_deep: rgba(0x242933ff),                      // --bg-deep: #242933
        bg_page: rgba(0x2e3440ff),                      // --bg-page: #2e3440
        bg_session_list: rgba(0x292f3aff),              // --bg-session-list: #292f3a
        bg_session_hover: rgba(0x374050ff),             // --bg-session-hover: #374050
        bg_session_detail: rgba(0x2b303cff),            // --bg-session-detail: #2b303c
        bg_card: rgba(0x3b4252ff),                      // --bg-card: #3b4252
        bg_raised: rgba(0x434c5eff),                    // --bg-raised: #434c5e
        bg_hover: rgba(0x4c566aff),                     // --bg-hover: #4c566a
        border_hairline: rgba(0xeceff421), // --border-hairline: rgba(236, 239, 244, 0.13)
        border_strong: rgba(0xeceff445),   // --border-strong: rgba(236, 239, 244, 0.27)
        card_last_border: rgba(0xeceff457), // --card-last-border: rgba(236, 239, 244, 0.34)
        focus_ring: rgba(0x88c0d07a),      // --focus-ring: rgba(136, 192, 208, 0.48)
        text_primary: rgba(0xeceff4ff),    // --text-primary: #eceff4
        text_secondary: rgba(0xd8dee9ff),  // --text-secondary: #d8dee9
        text_muted: rgba(0xa5b1c2ff),      // --text-muted: #a5b1c2
        btn_primary_bg: rgba(0x88c0d0ff),  // --btn-primary-bg: #88c0d0
        btn_primary_hover: rgba(0x9ed0deff), // --btn-primary-hover: #9ed0de
        btn_primary_ink: rgba(0x242933ff), // --btn-primary-ink: #242933
        btn_primary_highlight: rgba(0xffffff33), // --btn-primary-highlight: rgba(255, 255, 255, 0.2)
        chip_active_count: rgba(0x4c566aff),     // --chip-active-count: #4c566a
        accent_primary: rgba(0x88c0d0ff),        // --accent-primary: #88c0d0
        accent_amber: rgba(0xebcb8bff),          // --accent-amber: #ebcb8b
        accent_amber_ink: rgba(0xf3daa7ff),      // --accent-amber-ink: #f3daa7
        accent_amber_surface: rgba(0x3b362bff),  // --accent-amber-surface: #3b362b
        accent_amber_hover: rgba(0x4a4335ff),    // --accent-amber-hover: #4a4335
        accent_amber_border: rgba(0xebcb8b7a),   // --accent-amber-border: rgba(235, 203, 139, 0.48)
        accent_amber_border_hover: rgba(0xebcb8bb8), // --accent-amber-border-hover: rgba(235, 203, 139, 0.72)
        option_check_ink: rgba(0x242933ff),          // --option-check-ink: #242933
        status_positive: rgba(0xa3be8cff),           // --status-positive: #a3be8c
        status_positive_ink: rgba(0xbdd4a9ff),       // --status-positive-ink: #bdd4a9
        status_positive_surface: rgba(0x2c382fff),   // --status-positive-surface: #2c382f
        status_positive_hover: rgba(0x36453aff),     // --status-positive-hover: #36453a
        status_positive_border: rgba(0xa3be8c70), // --status-positive-border: rgba(163, 190, 140, 0.44)
        status_positive_border_hover: rgba(0xa3be8cad), // --status-positive-border-hover: rgba(163, 190, 140, 0.68)
        status_negative: rgba(0xbf616aff),              // --status-negative: #bf616a
        status_negative_ink: rgba(0xe0969dff),          // --status-negative-ink: #e0969d
        status_negative_surface: rgba(0xbf616a2e), // --status-negative-surface: rgba(191, 97, 106, 0.18)
        status_negative_border: rgba(0xbf616a80), // --status-negative-border: rgba(191, 97, 106, 0.5)
        msg_user_bg: rgba(0x3f4a5cff),            // --msg-user-bg: #3f4a5c
        msg_user_border: rgba(0x88c0d057),        // --msg-user-border: rgba(136, 192, 208, 0.34)
        msg_user_ink: rgba(0xeceff4ff),           // --msg-user-ink: #eceff4
        code_inline_ink: rgba(0xebcb8bff),        // --code-inline-ink: #ebcb8b
        link_ink: rgba(0x88c0d0ff),               // --link-ink: #88c0d0
        link_underline: rgba(0x88c0d08c),         // --link-underline: rgba(136, 192, 208, 0.55)
        diff_add_bg: rgba(0xa3be8c1f),            // --diff-add-bg: rgba(163, 190, 140, 0.12)
        diff_add_gutter_bg: rgba(0xa3be8c36),     // --diff-add-gutter-bg: rgba(163, 190, 140, 0.21)
        diff_add_ink: rgba(0xa3be8cff),           // --diff-add-ink: #a3be8c
        diff_del_bg: rgba(0xbf616a24),            // --diff-del-bg: rgba(191, 97, 106, 0.14)
        diff_del_gutter_bg: rgba(0xbf616a3d),     // --diff-del-gutter-bg: rgba(191, 97, 106, 0.24)
        diff_del_ink: rgba(0xe0969dff),           // --diff-del-ink: #e0969d
        diff_hunk_bg: rgba(0x81a1c124),           // --diff-hunk-bg: rgba(129, 161, 193, 0.14)
        diff_hunk_ink: rgba(0x88c0d0ff),          // --diff-hunk-ink: #88c0d0
        diff_renamed_ink: rgba(0xebcb8bff),       // --diff-renamed-ink: #ebcb8b
        menu_bg: rgba(0x3c4353ff), // --menu-bg: color-mix(in srgb, var(--bg-card) 92%, var(--bg-raised))
        menu_border: rgba(0xeceff421), // --menu-border: rgba(236, 239, 244, 0.13)
        menu_hover_bg: rgba(0xeceff414), // --menu-hover-bg: rgba(236, 239, 244, 0.08)
        menu_active_bg: rgba(0xeceff41f), // --menu-active-bg: rgba(236, 239, 244, 0.12)
        menu_divider: rgba(0xeceff417), // --menu-divider: rgba(236, 239, 244, 0.09)
        lifecycle_active_ink: rgba(0x88c0d0ff), // --lifecycle-active-ink: #88c0d0
        lifecycle_on_hold_ink: rgba(0xebcb8bff), // --lifecycle-on-hold-ink: #ebcb8b
        lifecycle_complete_ink: rgba(0xa3be8cff), // --lifecycle-complete-ink: #a3be8c
        lifecycle_dropped_ink: rgba(0xa5b1c2ff), // --lifecycle-dropped-ink: #a5b1c2
    }
}

fn nord_light() -> ThemeTokens {
    ThemeTokens {
        bg_deep: rgba(0xe5e9f0ff),                      // --bg-deep: #e5e9f0
        bg_page: rgba(0xeceff4ff),                      // --bg-page: #eceff4
        bg_session_list: rgba(0xe8ecf2ff),              // --bg-session-list: #e8ecf2
        bg_session_hover: rgba(0xd6dde8ff),             // --bg-session-hover: #d6dde8
        bg_session_detail: rgba(0xf7f9fcff),            // --bg-session-detail: #f7f9fc
        bg_card: rgba(0xf8fafcff),                      // --bg-card: #f8fafc
        bg_raised: rgba(0xe5e9f0ff),                    // --bg-raised: #e5e9f0
        bg_hover: rgba(0xd8dee9ff),                     // --bg-hover: #d8dee9
        border_hairline: rgba(0x2e344024),              // --border-hairline: rgba(46, 52, 64, 0.14)
        border_strong: rgba(0x2e344047),                // --border-strong: rgba(46, 52, 64, 0.28)
        card_last_border: rgba(0x2e34405c), // --card-last-border: rgba(46, 52, 64, 0.36)
        focus_ring: rgba(0x5e81ac6b),       // --focus-ring: rgba(94, 129, 172, 0.42)
        text_primary: rgba(0x2e3440ff),     // --text-primary: #2e3440
        text_secondary: rgba(0x3b4252ff),   // --text-secondary: #3b4252
        text_muted: rgba(0x4c566aff),       // --text-muted: #4c566a
        btn_primary_bg: rgba(0x466791ff),   // --btn-primary-bg: #466791
        btn_primary_hover: rgba(0x3a577dff), // --btn-primary-hover: #3a577d
        btn_primary_ink: rgba(0xffffffff),  // --btn-primary-ink: #ffffff
        btn_primary_highlight: rgba(0xffffff24), // --btn-primary-highlight: rgba(255, 255, 255, 0.14)
        chip_active_count: rgba(0xcbd3e0ff),     // --chip-active-count: #cbd3e0
        accent_primary: rgba(0x466791ff),        // --accent-primary: #466791
        accent_amber: rgba(0xb5822aff),          // --accent-amber: #b5822a
        accent_amber_ink: rgba(0x8c6119ff),      // --accent-amber-ink: #8c6119
        accent_amber_surface: rgba(0xf7f0e2ff),  // --accent-amber-surface: #f7f0e2
        accent_amber_hover: rgba(0xefe2caff),    // --accent-amber-hover: #efe2ca
        accent_amber_border: rgba(0xb5822a6b),   // --accent-amber-border: rgba(181, 130, 42, 0.42)
        accent_amber_border_hover: rgba(0xb5822aad), // --accent-amber-border-hover: rgba(181, 130, 42, 0.68)
        option_check_ink: rgba(0xffffffff),          // --option-check-ink: #ffffff
        status_positive: rgba(0x4f7a38ff),           // --status-positive: #4f7a38
        status_positive_ink: rgba(0x3c5f2aff),       // --status-positive-ink: #3c5f2a
        status_positive_surface: rgba(0xe8f0e4ff),   // --status-positive-surface: #e8f0e4
        status_positive_hover: rgba(0xd8e5d1ff),     // --status-positive-hover: #d8e5d1
        status_positive_border: rgba(0x4f7a386b), // --status-positive-border: rgba(79, 122, 56, 0.42)
        status_positive_border_hover: rgba(0x4f7a38ad), // --status-positive-border-hover: rgba(79, 122, 56, 0.68)
        status_negative: rgba(0xbf616aff),              // --status-negative: #bf616a
        status_negative_ink: rgba(0x944048ff),          // --status-negative-ink: #944048
        status_negative_surface: rgba(0xf6e7e9ff),      // --status-negative-surface: #f6e7e9
        status_negative_border: rgba(0xbf616a6b), // --status-negative-border: rgba(191, 97, 106, 0.42)
        msg_user_bg: rgba(0xe3ebf5ff),            // --msg-user-bg: #e3ebf5
        msg_user_border: rgba(0x5e81ac4c),        // --msg-user-border: rgba(94, 129, 172, 0.3)
        msg_user_ink: rgba(0x2e3440ff),           // --msg-user-ink: #2e3440
        code_inline_ink: rgba(0xa85b3bff),        // --code-inline-ink: #a85b3b
        link_ink: rgba(0x4c72a1ff),               // --link-ink: #4c72a1
        link_underline: rgba(0x4c72a173),         // --link-underline: rgba(76, 114, 161, 0.45)
        diff_add_bg: rgba(0xe8f0e4ff),            // --diff-add-bg: #e8f0e4
        diff_add_gutter_bg: rgba(0xd5e4ceff),     // --diff-add-gutter-bg: #d5e4ce
        diff_add_ink: rgba(0x3c5f2aff),           // --diff-add-ink: #3c5f2a
        diff_del_bg: rgba(0xf6e7e9ff),            // --diff-del-bg: #f6e7e9
        diff_del_gutter_bg: rgba(0xecd1d4ff),     // --diff-del-gutter-bg: #ecd1d4
        diff_del_ink: rgba(0x944048ff),           // --diff-del-ink: #944048
        diff_hunk_bg: rgba(0xe3ebf5ff),           // --diff-hunk-bg: #e3ebf5
        diff_hunk_ink: rgba(0x3b5d8aff),          // --diff-hunk-ink: #3b5d8a
        diff_renamed_ink: rgba(0x9e6e1eff),       // --diff-renamed-ink: #9e6e1e
        menu_bg: rgba(0xf8fafcf5),                // --menu-bg: rgba(248, 250, 252, 0.96)
        menu_border: rgba(0x2e34401c),            // --menu-border: rgba(46, 52, 64, 0.11)
        menu_hover_bg: rgba(0x2e34400f),          // --menu-hover-bg: rgba(46, 52, 64, 0.06)
        menu_active_bg: rgba(0x2e34401a),         // --menu-active-bg: rgba(46, 52, 64, 0.1)
        menu_divider: rgba(0x2e344014),           // --menu-divider: rgba(46, 52, 64, 0.08)
        lifecycle_active_ink: rgba(0x5e81acff),   // --lifecycle-active-ink: #5e81ac
        lifecycle_on_hold_ink: rgba(0xb5822aff),  // --lifecycle-on-hold-ink: #b5822a
        lifecycle_complete_ink: rgba(0x4f7a38ff), // --lifecycle-complete-ink: #4f7a38
        lifecycle_dropped_ink: rgba(0x64748bff),  // --lifecycle-dropped-ink: #64748b
    }
}

fn everforest_dark() -> ThemeTokens {
    ThemeTokens {
        bg_deep: rgba(0x232a2eff),                      // --bg-deep: #232a2e
        bg_page: rgba(0x2d353bff),                      // --bg-page: #2d353b
        bg_session_list: rgba(0x293136ff),              // --bg-session-list: #293136
        bg_session_hover: rgba(0x374247ff),             // --bg-session-hover: #374247
        bg_session_detail: rgba(0x283035ff),            // --bg-session-detail: #283035
        bg_card: rgba(0x343f44ff),                      // --bg-card: #343f44
        bg_raised: rgba(0x3d484dff),                    // --bg-raised: #3d484d
        bg_hover: rgba(0x475258ff),                     // --bg-hover: #475258
        border_hairline: rgba(0xd3c6aa24), // --border-hairline: rgba(211, 198, 170, 0.14)
        border_strong: rgba(0xd3c6aa47),   // --border-strong: rgba(211, 198, 170, 0.28)
        card_last_border: rgba(0xd3c6aa57), // --card-last-border: rgba(211, 198, 170, 0.34)
        focus_ring: rgba(0xa7c0807a),      // --focus-ring: rgba(167, 192, 128, 0.48)
        text_primary: rgba(0xd3c6aaff),    // --text-primary: #d3c6aa
        text_secondary: rgba(0xbfb399ff),  // --text-secondary: #bfb399
        text_muted: rgba(0xa8b5abff),      // --text-muted: #a8b5ab
        btn_primary_bg: rgba(0xa7c080ff),  // --btn-primary-bg: #a7c080
        btn_primary_hover: rgba(0xb8ce96ff), // --btn-primary-hover: #b8ce96
        btn_primary_ink: rgba(0x232a2eff), // --btn-primary-ink: #232a2e
        btn_primary_highlight: rgba(0xffffff33), // --btn-primary-highlight: rgba(255, 255, 255, 0.2)
        chip_active_count: rgba(0x4f585eff),     // --chip-active-count: #4f585e
        accent_primary: rgba(0xa7c080ff),        // --accent-primary: #a7c080
        accent_amber: rgba(0xdbbc7fff),          // --accent-amber: #dbbc7f
        accent_amber_ink: rgba(0xe8cfa0ff),      // --accent-amber-ink: #e8cfa0
        accent_amber_surface: rgba(0x3b3629ff),  // --accent-amber-surface: #3b3629
        accent_amber_hover: rgba(0x4a4433ff),    // --accent-amber-hover: #4a4433
        accent_amber_border: rgba(0xdbbc7f7a),   // --accent-amber-border: rgba(219, 188, 127, 0.48)
        accent_amber_border_hover: rgba(0xdbbc7fb8), // --accent-amber-border-hover: rgba(219, 188, 127, 0.72)
        option_check_ink: rgba(0x232a2eff),          // --option-check-ink: #232a2e
        status_positive: rgba(0x83c092ff),           // --status-positive: #83c092
        status_positive_ink: rgba(0xa2d4aeff),       // --status-positive-ink: #a2d4ae
        status_positive_surface: rgba(0x253830ff),   // --status-positive-surface: #253830
        status_positive_hover: rgba(0x2f473dff),     // --status-positive-hover: #2f473d
        status_positive_border: rgba(0x83c09270), // --status-positive-border: rgba(131, 192, 146, 0.44)
        status_positive_border_hover: rgba(0x83c092ad), // --status-positive-border-hover: rgba(131, 192, 146, 0.68)
        status_negative: rgba(0xe67e80ff),              // --status-negative: #e67e80
        status_negative_ink: rgba(0xf0a6a8ff),          // --status-negative-ink: #f0a6a8
        status_negative_surface: rgba(0xe67e8029), // --status-negative-surface: rgba(230, 126, 128, 0.16)
        status_negative_border: rgba(0xe67e807a), // --status-negative-border: rgba(230, 126, 128, 0.48)
        msg_user_bg: rgba(0x39463eff),            // --msg-user-bg: #39463e
        msg_user_border: rgba(0xa7c08057),        // --msg-user-border: rgba(167, 192, 128, 0.34)
        msg_user_ink: rgba(0xe4dac1ff),           // --msg-user-ink: #e4dac1
        code_inline_ink: rgba(0xdbbc7fff),        // --code-inline-ink: #dbbc7f
        link_ink: rgba(0x7fbbb3ff),               // --link-ink: #7fbbb3
        link_underline: rgba(0x7fbbb38c),         // --link-underline: rgba(127, 187, 179, 0.55)
        diff_add_bg: rgba(0xa7c0801f),            // --diff-add-bg: rgba(167, 192, 128, 0.12)
        diff_add_gutter_bg: rgba(0xa7c08036),     // --diff-add-gutter-bg: rgba(167, 192, 128, 0.21)
        diff_add_ink: rgba(0xa7c080ff),           // --diff-add-ink: #a7c080
        diff_del_bg: rgba(0xe67e8021),            // --diff-del-bg: rgba(230, 126, 128, 0.13)
        diff_del_gutter_bg: rgba(0xe67e8038),     // --diff-del-gutter-bg: rgba(230, 126, 128, 0.22)
        diff_del_ink: rgba(0xf0a6a8ff),           // --diff-del-ink: #f0a6a8
        diff_hunk_bg: rgba(0x7fbbb31f),           // --diff-hunk-bg: rgba(127, 187, 179, 0.12)
        diff_hunk_ink: rgba(0x7fbbb3ff),          // --diff-hunk-ink: #7fbbb3
        diff_renamed_ink: rgba(0xdbbc7fff),       // --diff-renamed-ink: #dbbc7f
        menu_bg: rgba(0x354045ff), // --menu-bg: color-mix(in srgb, var(--bg-card) 92%, var(--bg-raised))
        menu_border: rgba(0xd3c6aa24), // --menu-border: rgba(211, 198, 170, 0.14)
        menu_hover_bg: rgba(0xd3c6aa14), // --menu-hover-bg: rgba(211, 198, 170, 0.08)
        menu_active_bg: rgba(0xd3c6aa1f), // --menu-active-bg: rgba(211, 198, 170, 0.12)
        menu_divider: rgba(0xd3c6aa17), // --menu-divider: rgba(211, 198, 170, 0.09)
        lifecycle_active_ink: rgba(0x7fbbb3ff), // --lifecycle-active-ink: #7fbbb3
        lifecycle_on_hold_ink: rgba(0xdbbc7fff), // --lifecycle-on-hold-ink: #dbbc7f
        lifecycle_complete_ink: rgba(0xa7c080ff), // --lifecycle-complete-ink: #a7c080
        lifecycle_dropped_ink: rgba(0xa8b5abff), // --lifecycle-dropped-ink: #a8b5ab
    }
}

fn everforest_light() -> ThemeTokens {
    ThemeTokens {
        bg_deep: rgba(0xefebd4ff),                      // --bg-deep: #efebd4
        bg_page: rgba(0xfdf6e3ff),                      // --bg-page: #fdf6e3
        bg_session_list: rgba(0xf6f0dcff),              // --bg-session-list: #f6f0dc
        bg_session_hover: rgba(0xe4dfc6ff),             // --bg-session-hover: #e4dfc6
        bg_session_detail: rgba(0xfffbefff),            // --bg-session-detail: #fffbef
        bg_card: rgba(0xf4f0d9ff),                      // --bg-card: #f4f0d9
        bg_raised: rgba(0xefebd4ff),                    // --bg-raised: #efebd4
        bg_hover: rgba(0xe6e2ccff),                     // --bg-hover: #e6e2cc
        border_hairline: rgba(0x5c6a7229), // --border-hairline: rgba(92, 106, 114, 0.16)
        border_strong: rgba(0x5c6a724c),   // --border-strong: rgba(92, 106, 114, 0.3)
        card_last_border: rgba(0x5c6a7261), // --card-last-border: rgba(92, 106, 114, 0.38)
        focus_ring: rgba(0x8da10170),      // --focus-ring: rgba(141, 161, 1, 0.44)
        text_primary: rgba(0x465259ff),    // --text-primary: #465259
        text_secondary: rgba(0x546269ff),  // --text-secondary: #546269
        text_muted: rgba(0x5d6b5dff),      // --text-muted: #5d6b5d
        btn_primary_bg: rgba(0x465259ff),  // --btn-primary-bg: #465259
        btn_primary_hover: rgba(0x384349ff), // --btn-primary-hover: #384349
        btn_primary_ink: rgba(0xfdf6e3ff), // --btn-primary-ink: #fdf6e3
        btn_primary_highlight: rgba(0xfdf6e324), // --btn-primary-highlight: rgba(253, 246, 227, 0.14)
        chip_active_count: rgba(0xd9d5beff),     // --chip-active-count: #d9d5be
        accent_primary: rgba(0x667500ff),        // --accent-primary: #667500
        accent_amber: rgba(0xb88200ff),          // --accent-amber: #b88200
        accent_amber_ink: rgba(0x8a6100ff),      // --accent-amber-ink: #8a6100
        accent_amber_surface: rgba(0xf7eccdff),  // --accent-amber-surface: #f7eccd
        accent_amber_hover: rgba(0xefe0b4ff),    // --accent-amber-hover: #efe0b4
        accent_amber_border: rgba(0xb8820073),   // --accent-amber-border: rgba(184, 130, 0, 0.45)
        accent_amber_border_hover: rgba(0xb88200b2), // --accent-amber-border-hover: rgba(184, 130, 0, 0.7)
        option_check_ink: rgba(0xfdf6e3ff),          // --option-check-ink: #fdf6e3
        status_positive: rgba(0x288561ff),           // --status-positive: #288561
        status_positive_ink: rgba(0x1f6b4eff),       // --status-positive-ink: #1f6b4e
        status_positive_surface: rgba(0xe3f0e5ff),   // --status-positive-surface: #e3f0e5
        status_positive_hover: rgba(0xd1e6d5ff),     // --status-positive-hover: #d1e6d5
        status_positive_border: rgba(0x2885616b), // --status-positive-border: rgba(40, 133, 97, 0.42)
        status_positive_border_hover: rgba(0x288561ad), // --status-positive-border-hover: rgba(40, 133, 97, 0.68)
        status_negative: rgba(0xd43f3cff),              // --status-negative: #d43f3c
        status_negative_ink: rgba(0xa32a28ff),          // --status-negative-ink: #a32a28
        status_negative_surface: rgba(0xf8e2dcff),      // --status-negative-surface: #f8e2dc
        status_negative_border: rgba(0xd43f3c6b), // --status-negative-border: rgba(212, 63, 60, 0.42)
        msg_user_bg: rgba(0xebeed7ff),            // --msg-user-bg: #ebeed7
        msg_user_border: rgba(0x66750057),        // --msg-user-border: rgba(102, 117, 0, 0.34)
        msg_user_ink: rgba(0x384349ff),           // --msg-user-ink: #384349
        code_inline_ink: rgba(0xab4905ff),        // --code-inline-ink: #ab4905
        link_ink: rgba(0x246f99ff),               // --link-ink: #246f99
        link_underline: rgba(0x246f9973),         // --link-underline: rgba(36, 111, 153, 0.45)
        diff_add_bg: rgba(0xe7eed8ff),            // --diff-add-bg: #e7eed8
        diff_add_gutter_bg: rgba(0xd6e2bfff),     // --diff-add-gutter-bg: #d6e2bf
        diff_add_ink: rgba(0x4e5a00ff),           // --diff-add-ink: #4e5a00
        diff_del_bg: rgba(0xf8e2dcff),            // --diff-del-bg: #f8e2dc
        diff_del_gutter_bg: rgba(0xefc9bfff),     // --diff-del-gutter-bg: #efc9bf
        diff_del_ink: rgba(0xa32a28ff),           // --diff-del-ink: #a32a28
        diff_hunk_bg: rgba(0xe2edf0ff),           // --diff-hunk-bg: #e2edf0
        diff_hunk_ink: rgba(0x206388ff),          // --diff-hunk-ink: #206388
        diff_renamed_ink: rgba(0x8f6400ff),       // --diff-renamed-ink: #8f6400
        menu_bg: rgba(0xf4f0d9f5),                // --menu-bg: rgba(244, 240, 217, 0.96)
        menu_border: rgba(0x5c6a7224),            // --menu-border: rgba(92, 106, 114, 0.14)
        menu_hover_bg: rgba(0x5c6a7212),          // --menu-hover-bg: rgba(92, 106, 114, 0.07)
        menu_active_bg: rgba(0x5c6a721c),         // --menu-active-bg: rgba(92, 106, 114, 0.11)
        menu_divider: rgba(0x5c6a721a),           // --menu-divider: rgba(92, 106, 114, 0.1)
        lifecycle_active_ink: rgba(0x246f99ff),   // --lifecycle-active-ink: #246f99
        lifecycle_on_hold_ink: rgba(0x9c6d00ff),  // --lifecycle-on-hold-ink: #9c6d00
        lifecycle_complete_ink: rgba(0x667500ff), // --lifecycle-complete-ink: #667500
        lifecycle_dropped_ink: rgba(0x5d6b5dff),  // --lifecycle-dropped-ink: #5d6b5d
    }
}

fn solarized_dark() -> ThemeTokens {
    ThemeTokens {
        bg_deep: rgba(0x00212bff),                      // --bg-deep: #00212b
        bg_page: rgba(0x002b36ff),                      // --bg-page: #002b36
        bg_session_list: rgba(0x022630ff),              // --bg-session-list: #022630
        bg_session_hover: rgba(0x0a3b48ff),             // --bg-session-hover: #0a3b48
        bg_session_detail: rgba(0x01252eff),            // --bg-session-detail: #01252e
        bg_card: rgba(0x073642ff),                      // --bg-card: #073642
        bg_raised: rgba(0x0d4452ff),                    // --bg-raised: #0d4452
        bg_hover: rgba(0x145363ff),                     // --bg-hover: #145363
        border_hairline: rgba(0x93a1a12e), // --border-hairline: rgba(147, 161, 161, 0.18)
        border_strong: rgba(0x93a1a157),   // --border-strong: rgba(147, 161, 161, 0.34)
        card_last_border: rgba(0x93a1a166), // --card-last-border: rgba(147, 161, 161, 0.4)
        focus_ring: rgba(0x268bd285),      // --focus-ring: rgba(38, 139, 210, 0.52)
        text_primary: rgba(0xcbd4d4ff),    // --text-primary: #cbd4d4
        text_secondary: rgba(0xaebcbcff),  // --text-secondary: #aebcbc
        text_muted: rgba(0x93a1a1ff),      // --text-muted: #93a1a1
        btn_primary_bg: rgba(0x399be0ff),  // --btn-primary-bg: #399be0
        btn_primary_hover: rgba(0x52ace8ff), // --btn-primary-hover: #52ace8
        btn_primary_ink: rgba(0x00212bff), // --btn-primary-ink: #00212b
        btn_primary_highlight: rgba(0xffffff33), // --btn-primary-highlight: rgba(255, 255, 255, 0.2)
        chip_active_count: rgba(0x145363ff),     // --chip-active-count: #145363
        accent_primary: rgba(0x399be0ff),        // --accent-primary: #399be0
        accent_amber: rgba(0xcb9e1aff),          // --accent-amber: #cb9e1a
        accent_amber_ink: rgba(0xdfba49ff),      // --accent-amber-ink: #dfba49
        accent_amber_surface: rgba(0x252c1aff),  // --accent-amber-surface: #252c1a
        accent_amber_hover: rgba(0x323b22ff),    // --accent-amber-hover: #323b22
        accent_amber_border: rgba(0xb5890085),   // --accent-amber-border: rgba(181, 137, 0, 0.52)
        accent_amber_border_hover: rgba(0xb58900bf), // --accent-amber-border-hover: rgba(181, 137, 0, 0.75)
        option_check_ink: rgba(0x00212bff),          // --option-check-ink: #00212b
        status_positive: rgba(0x95ab08ff),           // --status-positive: #95ab08
        status_positive_ink: rgba(0xb2c738ff),       // --status-positive-ink: #b2c738
        status_positive_surface: rgba(0x123322ff),   // --status-positive-surface: #123322
        status_positive_hover: rgba(0x19442eff),     // --status-positive-hover: #19442e
        status_positive_border: rgba(0x85990080), // --status-positive-border: rgba(133, 153, 0, 0.5)
        status_positive_border_hover: rgba(0x859900b8), // --status-positive-border-hover: rgba(133, 153, 0, 0.72)
        status_negative: rgba(0xdc322fff),              // --status-negative: #dc322f
        status_negative_ink: rgba(0xf38886ff),          // --status-negative-ink: #f38886
        status_negative_surface: rgba(0xdc322f2e), // --status-negative-surface: rgba(220, 50, 47, 0.18)
        status_negative_border: rgba(0xdc322f85), // --status-negative-border: rgba(220, 50, 47, 0.52)
        msg_user_bg: rgba(0x0c414fff),            // --msg-user-bg: #0c414f
        msg_user_border: rgba(0x399be06b),        // --msg-user-border: rgba(57, 155, 224, 0.42)
        msg_user_ink: rgba(0xeee8d5ff),           // --msg-user-ink: #eee8d5
        code_inline_ink: rgba(0xe88254ff),        // --code-inline-ink: #e88254
        link_ink: rgba(0x45c0b6ff),               // --link-ink: #45c0b6
        link_underline: rgba(0x45c0b68c),         // --link-underline: rgba(69, 192, 182, 0.55)
        diff_add_bg: rgba(0x85990024),            // --diff-add-bg: rgba(133, 153, 0, 0.14)
        diff_add_gutter_bg: rgba(0x8599003d),     // --diff-add-gutter-bg: rgba(133, 153, 0, 0.24)
        diff_add_ink: rgba(0xb2c738ff),           // --diff-add-ink: #b2c738
        diff_del_bg: rgba(0xdc322f24),            // --diff-del-bg: rgba(220, 50, 47, 0.14)
        diff_del_gutter_bg: rgba(0xdc322f3d),     // --diff-del-gutter-bg: rgba(220, 50, 47, 0.24)
        diff_del_ink: rgba(0xf38886ff),           // --diff-del-ink: #f38886
        diff_hunk_bg: rgba(0x268bd224),           // --diff-hunk-bg: rgba(38, 139, 210, 0.14)
        diff_hunk_ink: rgba(0x57a9e6ff),          // --diff-hunk-ink: #57a9e6
        diff_renamed_ink: rgba(0xdfba49ff),       // --diff-renamed-ink: #dfba49
        menu_bg: rgba(0x073743ff), // --menu-bg: color-mix(in srgb, var(--bg-card) 92%, var(--bg-raised))
        menu_border: rgba(0x93a1a12e), // --menu-border: rgba(147, 161, 161, 0.18)
        menu_hover_bg: rgba(0x93a1a11a), // --menu-hover-bg: rgba(147, 161, 161, 0.1)
        menu_active_bg: rgba(0x93a1a126), // --menu-active-bg: rgba(147, 161, 161, 0.15)
        menu_divider: rgba(0x93a1a11f), // --menu-divider: rgba(147, 161, 161, 0.12)
        lifecycle_active_ink: rgba(0x399be0ff), // --lifecycle-active-ink: #399be0
        lifecycle_on_hold_ink: rgba(0xcb9e1aff), // --lifecycle-on-hold-ink: #cb9e1a
        lifecycle_complete_ink: rgba(0x95ab08ff), // --lifecycle-complete-ink: #95ab08
        lifecycle_dropped_ink: rgba(0x93a1a1ff), // --lifecycle-dropped-ink: #93a1a1
    }
}

fn solarized_light() -> ThemeTokens {
    ThemeTokens {
        bg_deep: rgba(0xe4ddc8ff),                      // --bg-deep: #e4ddc8
        bg_page: rgba(0xfdf6e3ff),                      // --bg-page: #fdf6e3
        bg_session_list: rgba(0xf5eedbff),              // --bg-session-list: #f5eedb
        bg_session_hover: rgba(0xe3d9beff),             // --bg-session-hover: #e3d9be
        bg_session_detail: rgba(0xfffaf0ff),            // --bg-session-detail: #fffaf0
        bg_card: rgba(0xeee8d5ff),                      // --bg-card: #eee8d5
        bg_raised: rgba(0xe4ddc8ff),                    // --bg-raised: #e4ddc8
        bg_hover: rgba(0xd8d0b8ff),                     // --bg-hover: #d8d0b8
        border_hairline: rgba(0x586e7529), // --border-hairline: rgba(88, 110, 117, 0.16)
        border_strong: rgba(0x586e7552),   // --border-strong: rgba(88, 110, 117, 0.32)
        card_last_border: rgba(0x586e7561), // --card-last-border: rgba(88, 110, 117, 0.38)
        focus_ring: rgba(0x268bd273),      // --focus-ring: rgba(38, 139, 210, 0.45)
        text_primary: rgba(0x3d5056ff),    // --text-primary: #3d5056
        text_secondary: rgba(0x485b61ff),  // --text-secondary: #485b61
        text_muted: rgba(0x4e636aff),      // --text-muted: #4e636a
        btn_primary_bg: rgba(0x1b6ca8ff),  // --btn-primary-bg: #1b6ca8
        btn_primary_hover: rgba(0x14578aff), // --btn-primary-hover: #14578a
        btn_primary_ink: rgba(0xfdf6e3ff), // --btn-primary-ink: #fdf6e3
        btn_primary_highlight: rgba(0xffffff24), // --btn-primary-highlight: rgba(255, 255, 255, 0.14)
        chip_active_count: rgba(0xd2cab2ff),     // --chip-active-count: #d2cab2
        accent_primary: rgba(0x1b6ca8ff),        // --accent-primary: #1b6ca8
        accent_amber: rgba(0x997300ff),          // --accent-amber: #997300
        accent_amber_ink: rgba(0x7a5c00ff),      // --accent-amber-ink: #7a5c00
        accent_amber_surface: rgba(0xf5e9c6ff),  // --accent-amber-surface: #f5e9c6
        accent_amber_hover: rgba(0xecdcadff),    // --accent-amber-hover: #ecdcad
        accent_amber_border: rgba(0x99730073),   // --accent-amber-border: rgba(153, 115, 0, 0.45)
        accent_amber_border_hover: rgba(0x997300b8), // --accent-amber-border-hover: rgba(153, 115, 0, 0.72)
        option_check_ink: rgba(0xfdf6e3ff),          // --option-check-ink: #fdf6e3
        status_positive: rgba(0x6b7b00ff),           // --status-positive: #6b7b00
        status_positive_ink: rgba(0x546100ff),       // --status-positive-ink: #546100
        status_positive_surface: rgba(0xeaedd1ff),   // --status-positive-surface: #eaedd1
        status_positive_hover: rgba(0xdce1b8ff),     // --status-positive-hover: #dce1b8
        status_positive_border: rgba(0x6b7b0070), // --status-positive-border: rgba(107, 123, 0, 0.44)
        status_positive_border_hover: rgba(0x6b7b00ad), // --status-positive-border-hover: rgba(107, 123, 0, 0.68)
        status_negative: rgba(0xcc2b28ff),              // --status-negative: #cc2b28
        status_negative_ink: rgba(0x9e1f1dff),          // --status-negative-ink: #9e1f1d
        status_negative_surface: rgba(0xf7dfd5ff),      // --status-negative-surface: #f7dfd5
        status_negative_border: rgba(0xcc2b286b), // --status-negative-border: rgba(204, 43, 40, 0.42)
        msg_user_bg: rgba(0xe2eaf0ff),            // --msg-user-bg: #e2eaf0
        msg_user_border: rgba(0x1b6ca857),        // --msg-user-border: rgba(27, 108, 168, 0.34)
        msg_user_ink: rgba(0x073642ff),           // --msg-user-ink: #073642
        code_inline_ink: rgba(0xb34010ff),        // --code-inline-ink: #b34010
        link_ink: rgba(0x1b6ca8ff),               // --link-ink: #1b6ca8
        link_underline: rgba(0x1b6ca873),         // --link-underline: rgba(27, 108, 168, 0.45)
        diff_add_bg: rgba(0xeaedd1ff),            // --diff-add-bg: #eaedd1
        diff_add_gutter_bg: rgba(0xd8deb6ff),     // --diff-add-gutter-bg: #d8deb6
        diff_add_ink: rgba(0x546100ff),           // --diff-add-ink: #546100
        diff_del_bg: rgba(0xf7dfd5ff),            // --diff-del-bg: #f7dfd5
        diff_del_gutter_bg: rgba(0xecc6b8ff),     // --diff-del-gutter-bg: #ecc6b8
        diff_del_ink: rgba(0x9e1f1dff),           // --diff-del-ink: #9e1f1d
        diff_hunk_bg: rgba(0xe2eaf0ff),           // --diff-hunk-bg: #e2eaf0
        diff_hunk_ink: rgba(0x185e92ff),          // --diff-hunk-ink: #185e92
        diff_renamed_ink: rgba(0x8a6800ff),       // --diff-renamed-ink: #8a6800
        menu_bg: rgba(0xeee8d5f5),                // --menu-bg: rgba(238, 232, 213, 0.96)
        menu_border: rgba(0x586e7524),            // --menu-border: rgba(88, 110, 117, 0.14)
        menu_hover_bg: rgba(0x586e7512),          // --menu-hover-bg: rgba(88, 110, 117, 0.07)
        menu_active_bg: rgba(0x586e751c),         // --menu-active-bg: rgba(88, 110, 117, 0.11)
        menu_divider: rgba(0x586e751a),           // --menu-divider: rgba(88, 110, 117, 0.1)
        lifecycle_active_ink: rgba(0x1b6ca8ff),   // --lifecycle-active-ink: #1b6ca8
        lifecycle_on_hold_ink: rgba(0x8c6900ff),  // --lifecycle-on-hold-ink: #8c6900
        lifecycle_complete_ink: rgba(0x647300ff), // --lifecycle-complete-ink: #647300
        lifecycle_dropped_ink: rgba(0x4e636aff),  // --lifecycle-dropped-ink: #4e636a
    }
}

static PALETTES: LazyLock<[[ThemeTokens; 2]; 8]> = LazyLock::new(|| {
    [
        [default_dark(), default_light()],
        [gruvbox_dark(), gruvbox_light()],
        [catppuccin_dark(), catppuccin_light()],
        [rose_pine_dark(), rose_pine_light()],
        [tokyo_night_dark(), tokyo_night_light()],
        [nord_dark(), nord_light()],
        [everforest_dark(), everforest_light()],
        [solarized_dark(), solarized_light()],
    ]
});

pub(super) fn palette(scheme: ColorSchemeId, mode: ThemeMode) -> &'static ThemeTokens {
    &PALETTES[scheme.index()][mode.index()]
}
