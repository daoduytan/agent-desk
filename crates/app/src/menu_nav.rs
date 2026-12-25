//! Pure keyboard navigation primitives shared across dropdown menus, popovers,
//! and context menus in the GPUI desktop app.

use gpui::Keystroke;

/// High-level keyboard navigation command recognized while a menu or popover is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuNavKey {
    MovePrev,
    MoveNext,
    MoveFirst,
    MoveLast,
    Confirm,
    Back,
    TabNext,
    TabPrev,
}

/// Classifies a GPUI `Keystroke` into a [`MenuNavKey`].
///
/// Any keystroke carrying a primary modifier (`platform`, `control`, or `alt`)
/// returns `None` so global/system shortcuts pass through untouched.
pub fn classify_menu_nav_key(ks: &Keystroke, allow_space_confirm: bool) -> Option<MenuNavKey> {
    let mods = ks.modifiers;
    if mods.platform || mods.control || mods.alt {
        return None;
    }
    let key = ks.key.as_str();
    match key {
        "up" if !mods.shift => Some(MenuNavKey::MovePrev),
        "down" if !mods.shift => Some(MenuNavKey::MoveNext),
        "home" if !mods.shift => Some(MenuNavKey::MoveFirst),
        "end" if !mods.shift => Some(MenuNavKey::MoveLast),
        "enter" if !mods.shift => Some(MenuNavKey::Confirm),
        "space" | " " if !mods.shift && allow_space_confirm => Some(MenuNavKey::Confirm),
        "left" | "backspace" if !mods.shift => Some(MenuNavKey::Back),
        "tab" if !mods.shift => Some(MenuNavKey::TabNext),
        "tab" if mods.shift => Some(MenuNavKey::TabPrev),
        _ => None,
    }
}

/// Returns the first index whose entry in `selectable` is `true`.
pub fn first_selectable_index(selectable: &[bool]) -> Option<usize> {
    selectable.iter().position(|&ok| ok)
}

/// Returns the last index whose entry in `selectable` is `true`.
pub fn last_selectable_index(selectable: &[bool]) -> Option<usize> {
    selectable.iter().rposition(|&ok| ok)
}

/// Keeps `current` if it is in bounds and selectable; otherwise falls back to
/// the first selectable index.
pub fn clamp_selectable_index(current: Option<usize>, selectable: &[bool]) -> Option<usize> {
    if let Some(idx) = current
        && selectable.get(idx).copied() == Some(true)
    {
        return Some(idx);
    }
    first_selectable_index(selectable)
}

/// Moves the highlighted menu index by `delta` (`> 0` forward, `< 0` backward),
/// skipping non-selectable entries (dividers, disabled/locked rows) with wrap-around.
///
/// When `current` is `None`:
/// - `delta > 0` selects the first selectable item.
/// - `delta < 0` selects the last selectable item.
/// - `delta == 0` selects the first selectable item.
pub fn move_selectable_index(
    current: Option<usize>,
    selectable: &[bool],
    delta: i32,
) -> Option<usize> {
    let len = selectable.len();
    if len == 0 || !selectable.iter().any(|&ok| ok) {
        return None;
    }
    if delta == 0 {
        return clamp_selectable_index(current, selectable);
    }
    let Some(start) = current.filter(|&i| i < len) else {
        return if delta > 0 {
            first_selectable_index(selectable)
        } else {
            last_selectable_index(selectable)
        };
    };

    let step_forward = delta > 0;
    let mut cursor = start;
    for _ in 0..len {
        cursor = if step_forward {
            (cursor + 1) % len
        } else {
            (cursor + len - 1) % len
        };
        if selectable[cursor] {
            return Some(cursor);
        }
    }
    None
}

/// Applies a movement [`MenuNavKey`] to `current` against a `selectable` mask.
pub fn apply_menu_nav_key(
    current: Option<usize>,
    selectable: &[bool],
    key: MenuNavKey,
) -> Option<usize> {
    match key {
        MenuNavKey::MovePrev => move_selectable_index(current, selectable, -1),
        MenuNavKey::MoveNext => move_selectable_index(current, selectable, 1),
        MenuNavKey::MoveFirst => first_selectable_index(selectable),
        MenuNavKey::MoveLast => last_selectable_index(selectable),
        MenuNavKey::Confirm | MenuNavKey::Back | MenuNavKey::TabNext | MenuNavKey::TabPrev => {
            clamp_selectable_index(current, selectable)
        }
    }
}

/// Cycles an index in `0..len` by `delta` (`> 0` next, `< 0` prev) with wrap-around.
pub fn cycle_index(len: usize, current: usize, delta: i32) -> Option<usize> {
    if len == 0 {
        return None;
    }
    let base = current % len;
    if delta > 0 {
        Some((base + 1) % len)
    } else if delta < 0 {
        Some((base + len - 1) % len)
    } else {
        Some(base)
    }
}

/// Computes the next focus index in a modal form's focus ring on `Tab` / `Shift+Tab`.
///
/// - When no field is currently focused (`None`): `Tab` focuses `0`, `Shift+Tab` focuses `total - 1`.
/// - When a field is focused (`Some(i)`): wraps cleanly in both directions.
pub fn next_focus_index(total: usize, current: Option<usize>, shift: bool) -> Option<usize> {
    if total == 0 {
        return None;
    }
    match current.filter(|&i| i < total) {
        None => Some(if shift { total - 1 } else { 0 }),
        Some(idx) => cycle_index(total, idx, if shift { -1 } else { 1 }),
    }
}

/// Moves the selected target branch inside the GitForge Cherry-pick modal by `delta`,
/// skipping non-selectable rows (such as the PR's original target branch).
pub fn move_cherry_pick_branch_index(
    current_branch: &str,
    branches: &[(&str, bool)],
    delta: i32,
) -> Option<usize> {
    let current = branches
        .iter()
        .position(|(name, selectable)| *selectable && *name == current_branch);
    let mask: Vec<bool> = branches.iter().map(|(_, ok)| *ok).collect();
    move_selectable_index(current, &mask, delta)
}

/// Selectable row inside the unified Agent/Model picker popover.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelPickerOption {
    Default,
    Model(String),
}

/// Builds the ordered list of keyboard-selectable options in the Agent/Model picker.
pub fn build_model_picker_options(
    is_model_locked: bool,
    has_search_query: bool,
    filtered_model_ids: &[String],
) -> Vec<ModelPickerOption> {
    if is_model_locked {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(filtered_model_ids.len() + usize::from(!has_search_query));
    if !has_search_query {
        out.push(ModelPickerOption::Default);
    }
    for id in filtered_model_ids {
        out.push(ModelPickerOption::Model(id.clone()));
    }
    out
}

/// Resolves the initial highlighted option index when opening or resetting the model picker.
pub fn initial_model_picker_index(
    options: &[ModelPickerOption],
    has_explicit_override: bool,
    active_effective_id: Option<&str>,
) -> Option<usize> {
    if options.is_empty() {
        return None;
    }
    if !has_explicit_override {
        if let Some(pos) = options
            .iter()
            .position(|opt| matches!(opt, ModelPickerOption::Default))
        {
            return Some(pos);
        }
        return Some(0);
    }
    if let Some(active_id) = active_effective_id
        && let Some(pos) = options
            .iter()
            .position(|opt| matches!(opt, ModelPickerOption::Model(id) if id == active_id))
    {
        return Some(pos);
    }
    Some(0)
}

/// Action rows inside the Composer `+` menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComposerPlusAction {
    AttachFile,
    ReferenceFile,
    InsertSkill,
    AttachWorkflow,
}

/// Ordered list of Composer `+` menu actions and whether each row is enabled.
pub fn composer_plus_menu_entries(attach_disabled: bool) -> [(ComposerPlusAction, bool); 4] {
    [
        (ComposerPlusAction::AttachFile, true),
        (ComposerPlusAction::ReferenceFile, true),
        (ComposerPlusAction::InsertSkill, true),
        (ComposerPlusAction::AttachWorkflow, !attach_disabled),
    ]
}

/// Action rows inside the Composer Thread (`ChatThreadBar`) dropdown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComposerThreadAction {
    OpenParent(String),
    SelectSession(String),
    CreateSubSession,
    DetachFromParent,
    AttachParent,
}

/// Action rows inside the Workflow Attach picker modal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkflowAttachPopoverAction {
    Custom,
    Handoff(String),
    Template(String),
    Preset(String),
}

/// Action rows inside the Chat Header `SessionMenu` popover.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeaderSessionMenuAction {
    TogglePin,
    ToggleAutoApprove,
    ToggleThinking,
    OpenGroupPicker,
    CreateSubSession,
    OpenParent(String),
    DetachFromParent,
    AttachParent,
    ToggleVoice,
    OpenVoiceSettings,
    OpenDefaultEditor(String),
    OpenInFinder(String),
    MoveProject,
    DeleteSession,
}

impl HeaderSessionMenuAction {
    /// Single-key quick shortcut active while the Chat Header Session menu is open.
    pub fn shortcut_key(&self) -> &'static str {
        match self {
            Self::TogglePin => "p",
            Self::ToggleAutoApprove => "a",
            Self::ToggleThinking => "t",
            Self::OpenGroupPicker => "g",
            Self::CreateSubSession => "n",
            Self::OpenParent(_) => "o",
            Self::DetachFromParent => "u",
            Self::AttachParent => "l",
            Self::ToggleVoice => "v",
            Self::OpenVoiceSettings => "s",
            Self::OpenDefaultEditor(_) => "e",
            Self::OpenInFinder(_) => "f",
            Self::MoveProject => "m",
            Self::DeleteSession => "d",
        }
    }
}

/// Resolves a single-key quick shortcut against the currently rendered, enabled
/// actions of the Chat Header Session menu.
pub fn header_session_menu_action_for_key(
    key: &str,
    actions: &[(HeaderSessionMenuAction, bool)],
) -> Option<HeaderSessionMenuAction> {
    let lower = key.to_ascii_lowercase();
    actions
        .iter()
        .find(|(action, enabled)| *enabled && action.shortcut_key() == lower)
        .map(|(action, _)| action.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::Modifiers;

    fn ks(key: &str, mods: Modifiers) -> Keystroke {
        Keystroke {
            modifiers: mods,
            key: key.to_string(),
            key_char: None,
        }
    }

    #[test]
    fn classify_menu_nav_key_maps_standard_keys_and_respects_modifiers() {
        let plain = Modifiers::default();
        let shift = Modifiers {
            shift: true,
            ..Modifiers::default()
        };
        let cmd = Modifiers {
            platform: true,
            ..Modifiers::default()
        };

        assert_eq!(
            classify_menu_nav_key(&ks("up", plain), true),
            Some(MenuNavKey::MovePrev)
        );
        assert_eq!(
            classify_menu_nav_key(&ks("down", plain), true),
            Some(MenuNavKey::MoveNext)
        );
        assert_eq!(
            classify_menu_nav_key(&ks("home", plain), true),
            Some(MenuNavKey::MoveFirst)
        );
        assert_eq!(
            classify_menu_nav_key(&ks("end", plain), true),
            Some(MenuNavKey::MoveLast)
        );
        assert_eq!(
            classify_menu_nav_key(&ks("enter", plain), false),
            Some(MenuNavKey::Confirm)
        );
        assert_eq!(
            classify_menu_nav_key(&ks("space", plain), true),
            Some(MenuNavKey::Confirm)
        );
        assert_eq!(
            classify_menu_nav_key(&ks(" ", plain), true),
            Some(MenuNavKey::Confirm)
        );
        assert_eq!(classify_menu_nav_key(&ks("space", plain), false), None);
        assert_eq!(
            classify_menu_nav_key(&ks("left", plain), true),
            Some(MenuNavKey::Back)
        );
        assert_eq!(
            classify_menu_nav_key(&ks("backspace", plain), true),
            Some(MenuNavKey::Back)
        );
        assert_eq!(
            classify_menu_nav_key(&ks("tab", plain), true),
            Some(MenuNavKey::TabNext)
        );
        assert_eq!(
            classify_menu_nav_key(&ks("tab", shift), true),
            Some(MenuNavKey::TabPrev)
        );

        // Shifted arrows or primary modifiers are ignored.
        assert_eq!(classify_menu_nav_key(&ks("down", shift), true), None);
        assert_eq!(classify_menu_nav_key(&ks("down", cmd), true), None);
        assert_eq!(classify_menu_nav_key(&ks("enter", cmd), true), None);
        assert_eq!(classify_menu_nav_key(&ks("a", plain), true), None);
    }

    #[test]
    fn move_selectable_index_skips_dividers_and_disabled_items_with_wrap() {
        // [selectable, divider, disabled, selectable, selectable]
        let mask = [true, false, false, true, true];

        // Starting from None: Down -> first selectable, Up -> last selectable.
        assert_eq!(move_selectable_index(None, &mask, 1), Some(0));
        assert_eq!(move_selectable_index(None, &mask, -1), Some(4));

        // Forward skips indices 1 and 2, then wraps from 4 -> 0.
        assert_eq!(move_selectable_index(Some(0), &mask, 1), Some(3));
        assert_eq!(move_selectable_index(Some(3), &mask, 1), Some(4));
        assert_eq!(move_selectable_index(Some(4), &mask, 1), Some(0));

        // Backward skips indices 2 and 1, and wraps from 0 -> 4.
        assert_eq!(move_selectable_index(Some(3), &mask, -1), Some(0));
        assert_eq!(move_selectable_index(Some(0), &mask, -1), Some(4));
    }

    #[test]
    fn move_selectable_index_handles_empty_all_disabled_and_single_item() {
        assert_eq!(move_selectable_index(None, &[], 1), None);
        assert_eq!(move_selectable_index(Some(0), &[false, false], 1), None);
        assert_eq!(
            move_selectable_index(Some(1), &[false, true, false], 1),
            Some(1)
        );
        assert_eq!(
            move_selectable_index(Some(1), &[false, true, false], -1),
            Some(1)
        );
    }

    #[test]
    fn clamp_and_apply_menu_nav_key_handle_shrinking_lists_and_home_end() {
        let mask = [false, true, true, false];
        assert_eq!(clamp_selectable_index(Some(9), &mask), Some(1));
        assert_eq!(clamp_selectable_index(Some(0), &mask), Some(1));
        assert_eq!(clamp_selectable_index(Some(2), &mask), Some(2));
        assert_eq!(
            apply_menu_nav_key(Some(2), &mask, MenuNavKey::MoveFirst),
            Some(1)
        );
        assert_eq!(
            apply_menu_nav_key(Some(1), &mask, MenuNavKey::MoveLast),
            Some(2)
        );
    }

    #[test]
    fn cycle_index_wraps_in_both_directions() {
        assert_eq!(cycle_index(0, 0, 1), None);
        assert_eq!(cycle_index(1, 0, 1), Some(0));
        assert_eq!(cycle_index(3, 0, 1), Some(1));
        assert_eq!(cycle_index(3, 2, 1), Some(0));
        assert_eq!(cycle_index(3, 0, -1), Some(2));
        assert_eq!(cycle_index(3, 1, -1), Some(0));
    }

    #[test]
    fn model_picker_options_and_initial_index_handle_default_override_and_search() {
        let ids = vec!["claude-sonnet".to_string(), "gpt-5".to_string()];

        // Locked agent produces no model options.
        assert!(build_model_picker_options(true, false, &ids).is_empty());

        // Without search query, Default comes first at index 0.
        let opts = build_model_picker_options(false, false, &ids);
        assert_eq!(
            opts,
            vec![
                ModelPickerOption::Default,
                ModelPickerOption::Model("claude-sonnet".to_string()),
                ModelPickerOption::Model("gpt-5".to_string()),
            ]
        );
        assert_eq!(initial_model_picker_index(&opts, false, None), Some(0));
        assert_eq!(
            initial_model_picker_index(&opts, true, Some("gpt-5")),
            Some(2)
        );
        assert_eq!(
            initial_model_picker_index(&opts, true, Some("missing")),
            Some(0)
        );

        // With search query, Default row is omitted and filtered models start at 0.
        let filtered = build_model_picker_options(false, true, &["gpt-5".to_string()]);
        assert_eq!(
            filtered,
            vec![ModelPickerOption::Model("gpt-5".to_string())]
        );
        assert_eq!(initial_model_picker_index(&filtered, false, None), Some(0));
    }

    #[test]
    fn composer_plus_menu_entries_disables_workflow_row_when_attach_disabled() {
        let enabled = composer_plus_menu_entries(false);
        assert!(enabled.iter().all(|(_, ok)| *ok));

        let disabled = composer_plus_menu_entries(true);
        let mask: Vec<bool> = disabled.iter().map(|(_, ok)| *ok).collect();
        assert_eq!(mask, vec![true, true, true, false]);
        assert_eq!(move_selectable_index(Some(2), &mask, 1), Some(0));
        assert_eq!(move_selectable_index(None, &mask, -1), Some(2));
    }

    #[test]
    fn next_focus_index_handles_empty_unfocused_and_wrap_around() {
        assert_eq!(next_focus_index(0, None, false), None);
        assert_eq!(next_focus_index(0, Some(0), true), None);

        assert_eq!(next_focus_index(4, None, false), Some(0));
        assert_eq!(next_focus_index(4, None, true), Some(3));
        assert_eq!(next_focus_index(4, Some(0), false), Some(1));
        assert_eq!(next_focus_index(4, Some(3), false), Some(0));
        assert_eq!(next_focus_index(4, Some(0), true), Some(3));
        assert_eq!(next_focus_index(4, Some(2), true), Some(1));
        // Out-of-bounds current resets safely.
        assert_eq!(next_focus_index(2, Some(9), false), Some(0));
    }

    #[test]
    fn move_cherry_pick_branch_index_skips_same_target_branch_and_wraps() {
        let branches = [
            ("main", false),
            ("release/1.0", true),
            ("release/1.1", true),
        ];
        assert_eq!(move_cherry_pick_branch_index("", &branches, 1), Some(1));
        assert_eq!(move_cherry_pick_branch_index("", &branches, -1), Some(2));
        assert_eq!(
            move_cherry_pick_branch_index("release/1.0", &branches, 1),
            Some(2)
        );
        assert_eq!(
            move_cherry_pick_branch_index("release/1.1", &branches, 1),
            Some(1)
        );
        assert_eq!(
            move_cherry_pick_branch_index("release/1.0", &branches, -1),
            Some(2)
        );
        assert_eq!(
            move_cherry_pick_branch_index("main", &[("main", false)], 1),
            None
        );
    }

    #[test]
    fn header_session_menu_shortcuts_are_unique_case_insensitive_and_respect_enabled() {
        use std::collections::HashSet;

        let actions = vec![
            (HeaderSessionMenuAction::TogglePin, true),
            (HeaderSessionMenuAction::ToggleAutoApprove, false),
            (HeaderSessionMenuAction::ToggleThinking, true),
            (HeaderSessionMenuAction::OpenGroupPicker, true),
            (HeaderSessionMenuAction::CreateSubSession, true),
            (HeaderSessionMenuAction::OpenParent("p1".to_string()), true),
            (HeaderSessionMenuAction::DetachFromParent, true),
            (HeaderSessionMenuAction::AttachParent, true),
            (HeaderSessionMenuAction::ToggleVoice, true),
            (HeaderSessionMenuAction::OpenVoiceSettings, true),
            (
                HeaderSessionMenuAction::OpenDefaultEditor("/tmp".to_string()),
                true,
            ),
            (
                HeaderSessionMenuAction::OpenInFinder("/tmp".to_string()),
                true,
            ),
            (HeaderSessionMenuAction::MoveProject, true),
            (HeaderSessionMenuAction::DeleteSession, true),
        ];

        let mut seen = HashSet::new();
        for (action, enabled) in &actions {
            let key = action.shortcut_key();
            assert!(
                seen.insert(key),
                "duplicate header session menu shortcut key {key}"
            );
            let expected = (*enabled).then(|| action.clone());
            assert_eq!(header_session_menu_action_for_key(key, &actions), expected);
            assert_eq!(
                header_session_menu_action_for_key(&key.to_ascii_uppercase(), &actions),
                expected
            );
        }
        assert_eq!(header_session_menu_action_for_key("z", &actions), None);
    }
}
