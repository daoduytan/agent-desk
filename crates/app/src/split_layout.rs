use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

use agent_desk_core::settings_store::SettingsStore;
use serde::{Deserialize, Serialize};

/// Bucket and key used to persist desktop split-pane layouts in `state.db`.
pub const SPLIT_LAYOUTS_SETTING_BUCKET: &str = "setting";
pub const SPLIT_LAYOUTS_SETTING_KEY: &str = "desktop_split_layouts_v1";

pub const MIN_SPLIT_PANE_PCT: f32 = 15.0;
pub const MAX_SPLIT_PANES: usize = 6;
pub const MAX_PERSISTED_PROJECT_LAYOUTS: usize = 20;

static NEXT_NODE_ID: AtomicU64 = AtomicU64::new(1);

fn next_node_id(prefix: &str) -> String {
    let seq = NEXT_NODE_ID.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}-{seq}")
}

/// Direction of a split container (`Column` = side-by-side, `Row` = stacked).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SplitDirection {
    Column,
    Row,
}

/// Content displayed inside a leaf pane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum SplitLeafTarget {
    Session {
        #[serde(rename = "sessionId")]
        session_id: String,
    },
    Subagent {
        #[serde(rename = "parentSessionId")]
        parent_session_id: String,
        #[serde(rename = "subagentId")]
        subagent_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SplitLeafNode {
    pub id: String,
    pub target: SplitLeafTarget,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SplitBranchNode {
    pub id: String,
    pub direction: SplitDirection,
    pub children: Vec<SplitLayoutNode>,
    pub sizes: Vec<f32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum SplitLayoutNode {
    Leaf(SplitLeafNode),
    Split(SplitBranchNode),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SplitWorkspaceLayout {
    pub root: SplitLayoutNode,
    pub focused_pane_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SplitScopeKey {
    Inbox,
    Project(String),
}

impl SplitScopeKey {
    pub fn from_selected_project(selected_project: Option<&str>) -> Self {
        match selected_project.map(str::trim).filter(|s| !s.is_empty()) {
            Some(proj) => Self::Project(proj.to_lowercase()),
            None => Self::Inbox,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersistedSplitLayoutEntry {
    pub layout: SplitWorkspaceLayout,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersistedSplitLayouts {
    pub version: u32,
    pub inbox: Option<PersistedSplitLayoutEntry>,
    #[serde(default)]
    pub projects: HashMap<String, PersistedSplitLayoutEntry>,
}

impl Default for PersistedSplitLayouts {
    fn default() -> Self {
        Self {
            version: 1,
            inbox: None,
            projects: HashMap::new(),
        }
    }
}

fn equal_sizes(count: usize) -> Vec<f32> {
    if count == 0 {
        return Vec::new();
    }
    let each = 100.0 / count as f32;
    let mut sizes = vec![each; count];
    if count > 1 {
        let prefix_sum: f32 = sizes[..count - 1].iter().sum();
        let last = 100.0 - prefix_sum;
        if last > 0.0 {
            sizes[count - 1] = last;
        }
    }
    sizes
}

fn normalize_sizes(sizes: &[f32]) -> Vec<f32> {
    if sizes.is_empty() {
        return Vec::new();
    }
    let total: f32 = sizes.iter().sum();
    if !total.is_finite() || total <= 0.0 {
        return equal_sizes(sizes.len());
    }
    let mut scaled: Vec<f32> = sizes.iter().map(|v| (v / total) * 100.0).collect();
    if scaled.len() > 1 {
        let prefix_sum: f32 = scaled[..scaled.len() - 1].iter().sum();
        let last = 100.0 - prefix_sum;
        if last > 0.0
            && let Some(slot) = scaled.last_mut()
        {
            *slot = last;
        }
    }
    scaled
}

fn collect_leaves<'a>(node: &'a SplitLayoutNode, out: &mut Vec<&'a SplitLeafNode>) {
    match node {
        SplitLayoutNode::Leaf(leaf) => out.push(leaf),
        SplitLayoutNode::Split(branch) => {
            for child in &branch.children {
                collect_leaves(child, out);
            }
        }
    }
}

fn find_leaf_by_id_ref<'a>(node: &'a SplitLayoutNode, pane_id: &str) -> Option<&'a SplitLeafNode> {
    match node {
        SplitLayoutNode::Leaf(leaf) if leaf.id == pane_id => Some(leaf),
        SplitLayoutNode::Leaf(_) => None,
        SplitLayoutNode::Split(branch) => branch
            .children
            .iter()
            .find_map(|child| find_leaf_by_id_ref(child, pane_id)),
    }
}

fn find_leaf_by_id_mut<'a>(
    node: &'a mut SplitLayoutNode,
    pane_id: &str,
) -> Option<&'a mut SplitLeafNode> {
    match node {
        SplitLayoutNode::Leaf(leaf) if leaf.id == pane_id => Some(leaf),
        SplitLayoutNode::Leaf(_) => None,
        SplitLayoutNode::Split(branch) => branch
            .children
            .iter_mut()
            .find_map(|child| find_leaf_by_id_mut(child, pane_id)),
    }
}

fn find_leaf_by_target_ref<'a>(
    node: &'a SplitLayoutNode,
    target: &SplitLeafTarget,
) -> Option<&'a SplitLeafNode> {
    match node {
        SplitLayoutNode::Leaf(leaf) if &leaf.target == target => Some(leaf),
        SplitLayoutNode::Leaf(_) => None,
        SplitLayoutNode::Split(branch) => branch
            .children
            .iter()
            .find_map(|child| find_leaf_by_target_ref(child, target)),
    }
}

fn find_subagent_by_parent_ref<'a>(
    node: &'a SplitLayoutNode,
    parent_session_id: &str,
) -> Option<&'a SplitLeafNode> {
    match node {
        SplitLayoutNode::Leaf(leaf) => match &leaf.target {
            SplitLeafTarget::Subagent {
                parent_session_id: pid,
                ..
            } if pid == parent_session_id => Some(leaf),
            _ => None,
        },
        SplitLayoutNode::Split(branch) => branch
            .children
            .iter()
            .find_map(|child| find_subagent_by_parent_ref(child, parent_session_id)),
    }
}

fn insert_split_in_place(
    node: &mut SplitLayoutNode,
    target_pane_id: &str,
    direction: SplitDirection,
    new_leaf: SplitLeafNode,
) -> bool {
    let placeholder = SplitLayoutNode::Leaf(SplitLeafNode {
        id: String::new(),
        target: SplitLeafTarget::Session {
            session_id: String::new(),
        },
    });
    let owned = std::mem::replace(node, placeholder);
    let (updated, inserted) = insert_split_node_clean(owned, target_pane_id, direction, new_leaf);
    *node = updated;
    inserted
}

fn insert_split_node_clean(
    node: SplitLayoutNode,
    target_pane_id: &str,
    direction: SplitDirection,
    new_leaf: SplitLeafNode,
) -> (SplitLayoutNode, bool) {
    match node {
        SplitLayoutNode::Leaf(leaf) => {
            if leaf.id != target_pane_id {
                return (SplitLayoutNode::Leaf(leaf), false);
            }
            let branch = SplitBranchNode {
                id: next_node_id("split"),
                direction,
                children: vec![SplitLayoutNode::Leaf(leaf), SplitLayoutNode::Leaf(new_leaf)],
                sizes: vec![50.0, 50.0],
            };
            (SplitLayoutNode::Split(branch), true)
        }
        SplitLayoutNode::Split(mut branch) => {
            if branch.direction == direction
                && let Some(idx) = branch.children.iter().position(
                    |child| matches!(child, SplitLayoutNode::Leaf(l) if l.id == target_pane_id),
                )
            {
                let share = branch.sizes.get(idx).copied().unwrap_or(50.0);
                let half = share / 2.0;
                let other_half = share - half;
                branch
                    .children
                    .insert(idx.saturating_add(1), SplitLayoutNode::Leaf(new_leaf));
                if branch.sizes.len() == branch.children.len() - 1 {
                    branch.sizes[idx] = half;
                    branch.sizes.insert(idx.saturating_add(1), other_half);
                } else {
                    branch.sizes = equal_sizes(branch.children.len());
                }
                return (SplitLayoutNode::Split(branch), true);
            }

            let mut pending = Some(new_leaf);
            let mut inserted = false;
            for child in &mut branch.children {
                if !inserted && let Some(leaf_to_insert) = pending.take() {
                    let found_inside = find_leaf_by_id_ref(child, target_pane_id).is_some();
                    if found_inside {
                        inserted =
                            insert_split_in_place(child, target_pane_id, direction, leaf_to_insert);
                    } else {
                        pending = Some(leaf_to_insert);
                    }
                }
            }
            (SplitLayoutNode::Split(branch), inserted)
        }
    }
}

fn remove_leaf_node(node: SplitLayoutNode, pane_id: &str) -> (Option<SplitLayoutNode>, bool) {
    match node {
        SplitLayoutNode::Leaf(leaf) => {
            if leaf.id == pane_id {
                (None, true)
            } else {
                (Some(SplitLayoutNode::Leaf(leaf)), false)
            }
        }
        SplitLayoutNode::Split(branch) => {
            let mut removed = false;
            let mut next_children = Vec::with_capacity(branch.children.len());
            let mut next_sizes = Vec::with_capacity(branch.sizes.len());
            for (idx, child) in branch.children.into_iter().enumerate() {
                let sz = branch.sizes.get(idx).copied().unwrap_or(0.0);
                let (opt_child, did_remove) = remove_leaf_node(child, pane_id);
                if did_remove {
                    removed = true;
                }
                if let Some(kept) = opt_child {
                    next_children.push(kept);
                    next_sizes.push(sz);
                }
            }
            if next_children.is_empty() {
                return (None, removed);
            }
            if next_children.len() == 1 {
                return (next_children.into_iter().next(), removed);
            }
            let normalized = normalize_sizes(&next_sizes);
            (
                Some(SplitLayoutNode::Split(SplitBranchNode {
                    id: branch.id,
                    direction: branch.direction,
                    children: next_children,
                    sizes: normalized,
                })),
                removed,
            )
        }
    }
}

fn find_branch_mut<'a>(
    node: &'a mut SplitLayoutNode,
    branch_id: &str,
) -> Option<&'a mut SplitBranchNode> {
    match node {
        SplitLayoutNode::Leaf(_) => None,
        SplitLayoutNode::Split(branch) => {
            if branch.id == branch_id {
                return Some(branch);
            }
            branch
                .children
                .iter_mut()
                .find_map(|child| find_branch_mut(child, branch_id))
        }
    }
}

fn compute_axis_fraction(
    node: &SplitLayoutNode,
    target_branch_id: &str,
    direction: SplitDirection,
    accumulated: f32,
) -> Option<f32> {
    match node {
        SplitLayoutNode::Leaf(_) => None,
        SplitLayoutNode::Split(branch) => {
            if branch.id == target_branch_id {
                return Some(accumulated);
            }
            for (idx, child) in branch.children.iter().enumerate() {
                let child_factor = if branch.direction == direction {
                    branch.sizes.get(idx).copied().unwrap_or(0.0) / 100.0
                } else {
                    1.0
                };
                if let Some(found) = compute_axis_fraction(
                    child,
                    target_branch_id,
                    direction,
                    accumulated * child_factor,
                ) {
                    return Some(found);
                }
            }
            None
        }
    }
}

impl SplitWorkspaceLayout {
    pub fn create_single_pane(target: SplitLeafTarget) -> Self {
        let id = next_node_id("pane");
        Self {
            root: SplitLayoutNode::Leaf(SplitLeafNode {
                id: id.clone(),
                target,
            }),
            focused_pane_id: id,
        }
    }

    pub fn list_leaves(&self) -> Vec<&SplitLeafNode> {
        let mut out = Vec::new();
        collect_leaves(&self.root, &mut out);
        out
    }

    pub fn pane_count(&self) -> usize {
        self.list_leaves().len()
    }

    pub fn is_split(&self) -> bool {
        self.pane_count() > 1
    }

    pub fn find_leaf_by_id(&self, pane_id: &str) -> Option<&SplitLeafNode> {
        find_leaf_by_id_ref(&self.root, pane_id)
    }

    pub fn find_leaf_by_target(&self, target: &SplitLeafTarget) -> Option<&SplitLeafNode> {
        find_leaf_by_target_ref(&self.root, target)
    }

    pub fn contains_session(&self, session_id: &str) -> bool {
        self.list_leaves().iter().any(|leaf| {
            matches!(&leaf.target, SplitLeafTarget::Session { session_id: sid } if sid == session_id)
        })
    }

    pub fn find_subagent_leaf_by_parent(&self, parent_session_id: &str) -> Option<&SplitLeafNode> {
        find_subagent_by_parent_ref(&self.root, parent_session_id)
    }

    pub fn focused_leaf(&self) -> Option<&SplitLeafNode> {
        self.find_leaf_by_id(&self.focused_pane_id)
            .or_else(|| self.list_leaves().into_iter().next())
    }

    pub fn focused_session_id(&self) -> Option<String> {
        let leaves = self.list_leaves();
        let focused = self.focused_leaf()?;
        match &focused.target {
            SplitLeafTarget::Session { session_id } => Some(session_id.clone()),
            SplitLeafTarget::Subagent {
                parent_session_id, ..
            } => {
                if !parent_session_id.trim().is_empty() {
                    Some(parent_session_id.clone())
                } else {
                    leaves.into_iter().find_map(|leaf| match &leaf.target {
                        SplitLeafTarget::Session { session_id } => Some(session_id.clone()),
                        SplitLeafTarget::Subagent { .. } => None,
                    })
                }
            }
        }
    }

    pub fn focus_pane(&mut self, pane_id: &str) -> bool {
        if self.find_leaf_by_id(pane_id).is_some() {
            self.focused_pane_id = pane_id.to_string();
            true
        } else {
            false
        }
    }

    pub fn cycle_focus_pane(&mut self, delta: i32) -> Option<String> {
        let ids: Vec<String> = self
            .list_leaves()
            .into_iter()
            .map(|l| l.id.clone())
            .collect();
        if ids.is_empty() {
            return None;
        }
        let len = ids.len() as isize;
        let current = ids
            .iter()
            .position(|id| id == &self.focused_pane_id)
            .unwrap_or(0) as isize;
        let next = (current + delta as isize).rem_euclid(len) as usize;
        let next_id = ids[next].clone();
        self.focused_pane_id = next_id.clone();
        Some(next_id)
    }

    pub fn split_pane(
        &mut self,
        target_pane_id: &str,
        direction: SplitDirection,
        new_target: SplitLeafTarget,
    ) -> Result<String, &'static str> {
        if self.pane_count() >= MAX_SPLIT_PANES {
            return Err("Đã đạt giới hạn tối đa 6 pane mở song song.");
        }
        let resolved_target = if self.find_leaf_by_id(target_pane_id).is_some() {
            target_pane_id.to_string()
        } else if let Some(focused) = self.focused_leaf() {
            focused.id.clone()
        } else {
            return Err("Không tìm thấy pane để chia đôi.");
        };

        let new_id = next_node_id("pane");
        let new_leaf = SplitLeafNode {
            id: new_id.clone(),
            target: new_target,
        };
        if insert_split_in_place(&mut self.root, &resolved_target, direction, new_leaf) {
            self.focused_pane_id = new_id.clone();
            Ok(new_id)
        } else {
            Err("Không thể chia đôi pane này.")
        }
    }

    pub fn open_or_focus_session(&mut self, session_id: String) {
        let target = SplitLeafTarget::Session {
            session_id: session_id.clone(),
        };
        if let Some(existing) = self.find_leaf_by_target(&target) {
            self.focused_pane_id = existing.id.clone();
            return;
        }
        let fallback_id = self.focused_leaf().map(|leaf| leaf.id.clone());
        let Some(target_pane_id) = fallback_id else {
            return;
        };
        if let Some(leaf) = find_leaf_by_id_mut(&mut self.root, &target_pane_id) {
            leaf.target = target;
            self.focused_pane_id = target_pane_id;
        }
    }

    pub fn open_or_focus_subagent(
        &mut self,
        parent_session_id: String,
        subagent_id: String,
    ) -> Result<String, &'static str> {
        let exact = SplitLeafTarget::Subagent {
            parent_session_id: parent_session_id.clone(),
            subagent_id: subagent_id.clone(),
        };
        if let Some(existing) = self.find_leaf_by_target(&exact) {
            let id = existing.id.clone();
            self.focused_pane_id = id.clone();
            return Ok(id);
        }
        if let Some(sibling_sub) = self.find_subagent_leaf_by_parent(&parent_session_id) {
            let pane_id = sibling_sub.id.clone();
            if let Some(leaf) = find_leaf_by_id_mut(&mut self.root, &pane_id) {
                leaf.target = exact;
                self.focused_pane_id = pane_id.clone();
                return Ok(pane_id);
            }
        }
        let anchor_id = self
            .find_leaf_by_target(&SplitLeafTarget::Session {
                session_id: parent_session_id,
            })
            .or_else(|| self.focused_leaf())
            .map(|leaf| leaf.id.clone())
            .ok_or("Không tìm thấy pane cha để mở subagent.")?;
        self.split_pane(&anchor_id, SplitDirection::Column, exact)
    }

    pub fn close_pane(&mut self, pane_id: &str) -> bool {
        let leaves_before: Vec<String> = self
            .list_leaves()
            .into_iter()
            .map(|l| l.id.clone())
            .collect();
        if leaves_before.len() <= 1 {
            return false;
        }
        let Some(pos) = leaves_before.iter().position(|id| id == pane_id) else {
            return false;
        };
        let placeholder = SplitLayoutNode::Leaf(SplitLeafNode {
            id: String::new(),
            target: SplitLeafTarget::Session {
                session_id: String::new(),
            },
        });
        let owned = std::mem::replace(&mut self.root, placeholder);
        let (opt_root, removed) = remove_leaf_node(owned, pane_id);
        let Some(next_root) = opt_root else {
            return false;
        };
        self.root = next_root;
        if removed && self.focused_pane_id == pane_id {
            let next_ids: Vec<String> = self
                .list_leaves()
                .into_iter()
                .map(|l| l.id.clone())
                .collect();
            let next_idx = pos.min(next_ids.len().saturating_sub(1));
            if let Some(next_focus) = next_ids.get(next_idx) {
                self.focused_pane_id = next_focus.clone();
            }
        }
        removed
    }

    pub fn maximize_pane(&mut self, pane_id: &str) -> bool {
        let Some(leaf) = self.find_leaf_by_id(pane_id).cloned() else {
            return false;
        };
        self.focused_pane_id = leaf.id.clone();
        self.root = SplitLayoutNode::Leaf(leaf);
        true
    }

    pub fn resize_branch_pair(
        &mut self,
        branch_id: &str,
        left_index: usize,
        new_left_pct: f32,
    ) -> bool {
        let Some(branch) = find_branch_mut(&mut self.root, branch_id) else {
            return false;
        };
        if left_index.saturating_add(1) >= branch.sizes.len() || !new_left_pct.is_finite() {
            return false;
        }
        let pair_total = branch.sizes[left_index] + branch.sizes[left_index + 1];
        if !pair_total.is_finite() || pair_total <= 0.0 {
            return false;
        }
        let effective_min = MIN_SPLIT_PANE_PCT.min(pair_total / 2.0).max(0.0);
        let clamped_left = new_left_pct.clamp(effective_min, pair_total - effective_min);
        let clamped_right = pair_total - clamped_left;
        branch.sizes[left_index] = clamped_left;
        branch.sizes[left_index + 1] = clamped_right;
        true
    }

    pub fn reset_branch_sizes(&mut self, branch_id: &str) -> bool {
        let Some(branch) = find_branch_mut(&mut self.root, branch_id) else {
            return false;
        };
        branch.sizes = equal_sizes(branch.children.len());
        true
    }

    pub fn branch_axis_fraction(&self, branch_id: &str, direction: SplitDirection) -> f32 {
        compute_axis_fraction(&self.root, branch_id, direction, 1.0).unwrap_or(1.0)
    }

    pub fn prune_missing_sessions(&mut self, valid_session_ids: &HashSet<String>) -> bool {
        let mut changed = false;
        loop {
            let leaves = self.list_leaves();
            if leaves.len() <= 1 {
                break;
            }
            let to_remove = leaves.into_iter().find_map(|leaf| {
                let missing = match &leaf.target {
                    SplitLeafTarget::Session { session_id } => {
                        !valid_session_ids.contains(session_id)
                    }
                    SplitLeafTarget::Subagent {
                        parent_session_id, ..
                    } => !valid_session_ids.contains(parent_session_id),
                };
                missing.then(|| leaf.id.clone())
            });
            let Some(pane_id) = to_remove else {
                break;
            };
            if self.close_pane(&pane_id) {
                changed = true;
            } else {
                break;
            }
        }
        changed
    }
}

/// Manages per-scope split layouts with LRU eviction and SQLite persistence.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SplitWorkspaceManager {
    pub layouts_by_scope: PersistedSplitLayouts,
}

fn sanitize_layout_node(node: SplitLayoutNode) -> Option<SplitLayoutNode> {
    match node {
        SplitLayoutNode::Leaf(leaf) => {
            if leaf.id.trim().is_empty() {
                return None;
            }
            match &leaf.target {
                SplitLeafTarget::Session { session_id } if session_id.trim().is_empty() => None,
                SplitLeafTarget::Subagent {
                    parent_session_id,
                    subagent_id,
                } if parent_session_id.trim().is_empty() || subagent_id.trim().is_empty() => None,
                _ => Some(SplitLayoutNode::Leaf(leaf)),
            }
        }
        SplitLayoutNode::Split(branch) => {
            let mut next_children = Vec::with_capacity(branch.children.len());
            let mut next_sizes = Vec::with_capacity(branch.children.len());
            let sizes_match = branch.sizes.len() == branch.children.len();
            for (idx, child) in branch.children.into_iter().enumerate() {
                let Some(clean_child) = sanitize_layout_node(child) else {
                    continue;
                };
                let sz = if sizes_match {
                    let raw = branch.sizes[idx];
                    if raw.is_finite() && raw > 0.0 {
                        raw
                    } else {
                        0.0
                    }
                } else {
                    0.0
                };
                next_children.push(clean_child);
                next_sizes.push(sz);
            }
            if next_children.is_empty() {
                return None;
            }
            if next_children.len() == 1 {
                return next_children.into_iter().next();
            }
            let normalized = if next_sizes.iter().all(|s| *s > 0.0) {
                normalize_sizes(&next_sizes)
            } else {
                equal_sizes(next_children.len())
            };
            let id = if branch.id.trim().is_empty() {
                next_node_id("split")
            } else {
                branch.id
            };
            Some(SplitLayoutNode::Split(SplitBranchNode {
                id,
                direction: branch.direction,
                children: next_children,
                sizes: normalized,
            }))
        }
    }
}

fn sanitize_layout(layout: SplitWorkspaceLayout) -> Option<SplitWorkspaceLayout> {
    let root = sanitize_layout_node(layout.root)?;
    let mut leaves = Vec::new();
    collect_leaves(&root, &mut leaves);
    let first_id = leaves.first()?.id.clone();
    let focused_pane_id = if leaves.iter().any(|l| l.id == layout.focused_pane_id) {
        layout.focused_pane_id
    } else {
        first_id
    };
    Some(SplitWorkspaceLayout {
        root,
        focused_pane_id,
    })
}

impl SplitWorkspaceManager {
    pub fn load_from_store(store: &SettingsStore) -> Self {
        let Ok(Some(raw)) = store.get_kv(SPLIT_LAYOUTS_SETTING_BUCKET, SPLIT_LAYOUTS_SETTING_KEY)
        else {
            return Self::default();
        };
        let Ok(mut parsed) = serde_json::from_str::<PersistedSplitLayouts>(&raw) else {
            return Self::default();
        };
        parsed.version = 1;
        parsed.inbox = parsed.inbox.and_then(|mut entry| {
            entry.layout = sanitize_layout(entry.layout)?;
            Some(entry)
        });
        parsed.projects = parsed
            .projects
            .into_iter()
            .filter_map(|(k, mut entry)| {
                entry.layout = sanitize_layout(entry.layout)?;
                Some((k, entry))
            })
            .collect();
        let mut mgr = Self {
            layouts_by_scope: parsed,
        };
        mgr.evict_lru_projects();
        mgr
    }

    pub fn save_to_store(&self, store: &SettingsStore) -> Result<(), String> {
        let payload = serde_json::to_string(&self.layouts_by_scope)
            .map_err(|err| format!("Không thể serialize bố cục split: {err}"))?;
        store
            .set_kv(
                SPLIT_LAYOUTS_SETTING_BUCKET,
                SPLIT_LAYOUTS_SETTING_KEY,
                &payload,
            )
            .map_err(|err| format!("Không thể lưu bố cục split: {err}"))
    }

    pub fn layout_for_scope(&self, scope: &SplitScopeKey) -> Option<&SplitWorkspaceLayout> {
        match scope {
            SplitScopeKey::Inbox => self.layouts_by_scope.inbox.as_ref().map(|e| &e.layout),
            SplitScopeKey::Project(key) => {
                self.layouts_by_scope.projects.get(key).map(|e| &e.layout)
            }
        }
    }

    pub fn layout_for_scope_mut(
        &mut self,
        scope: &SplitScopeKey,
        now_ms: i64,
    ) -> Option<&mut SplitWorkspaceLayout> {
        let entry = match scope {
            SplitScopeKey::Inbox => self.layouts_by_scope.inbox.as_mut()?,
            SplitScopeKey::Project(key) => self.layouts_by_scope.projects.get_mut(key)?,
        };
        entry.updated_at_ms = now_ms;
        Some(&mut entry.layout)
    }

    pub fn ensure_scope_layout(
        &mut self,
        scope: &SplitScopeKey,
        fallback_session_id: Option<&str>,
        now_ms: i64,
    ) -> Option<&mut SplitWorkspaceLayout> {
        let exists = self.layout_for_scope(scope).is_some();
        if !exists {
            let sid = fallback_session_id?.trim();
            if sid.is_empty() {
                return None;
            }
            let layout = SplitWorkspaceLayout::create_single_pane(SplitLeafTarget::Session {
                session_id: sid.to_string(),
            });
            self.set_scope_layout(scope, layout, now_ms);
        }
        self.layout_for_scope_mut(scope, now_ms)
    }

    pub fn set_scope_layout(
        &mut self,
        scope: &SplitScopeKey,
        layout: SplitWorkspaceLayout,
        now_ms: i64,
    ) {
        let entry = PersistedSplitLayoutEntry {
            layout,
            updated_at_ms: now_ms,
        };
        match scope {
            SplitScopeKey::Inbox => self.layouts_by_scope.inbox = Some(entry),
            SplitScopeKey::Project(key) => {
                self.layouts_by_scope.projects.insert(key.clone(), entry);
                self.evict_lru_projects();
            }
        }
    }

    pub fn evict_lru_projects(&mut self) {
        let len = self.layouts_by_scope.projects.len();
        if len <= MAX_PERSISTED_PROJECT_LAYOUTS {
            return;
        }
        let mut keys_by_age: Vec<(String, i64)> = self
            .layouts_by_scope
            .projects
            .iter()
            .map(|(k, v)| (k.clone(), v.updated_at_ms))
            .collect();
        keys_by_age.sort_by_key(|(_, ts)| *ts);
        let to_drop = len.saturating_sub(MAX_PERSISTED_PROJECT_LAYOUTS);
        for (key, _) in keys_by_age.into_iter().take(to_drop) {
            self.layouts_by_scope.projects.remove(&key);
        }
    }

    pub fn prune_all(&mut self, valid_session_ids: &HashSet<String>) -> bool {
        let mut changed = false;
        if let Some(inbox) = self.layouts_by_scope.inbox.as_mut()
            && inbox.layout.prune_missing_sessions(valid_session_ids)
        {
            changed = true;
        }
        for entry in self.layouts_by_scope.projects.values_mut() {
            if entry.layout.prune_missing_sessions(valid_session_ids) {
                changed = true;
            }
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
                "agent-desk-split-{label}-{}-{nanos}",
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

    fn sess(id: &str) -> SplitLeafTarget {
        SplitLeafTarget::Session {
            session_id: id.to_string(),
        }
    }

    #[test]
    fn split_same_direction_nested_direction_and_max_limit() {
        let mut layout = SplitWorkspaceLayout::create_single_pane(sess("s1"));
        let p1 = layout.focused_pane_id.clone();

        // Same direction inserts sibling with split share (50/50)
        let p2 = layout
            .split_pane(&p1, SplitDirection::Column, sess("s2"))
            .expect("split p2");
        let p3 = layout
            .split_pane(&p2, SplitDirection::Column, sess("s3"))
            .expect("split p3");
        assert_eq!(layout.pane_count(), 3);
        assert!(layout.is_split());
        assert_eq!(layout.focused_pane_id, p3);

        // Nested perpendicular split wraps leaf p3 in a Row branch
        let p4 = layout
            .split_pane(&p3, SplitDirection::Row, sess("s4"))
            .expect("split p4");
        assert_eq!(layout.pane_count(), 4);
        assert_eq!(layout.focused_pane_id, p4);

        // Fill to MAX_SPLIT_PANES (6) and reject 7th
        let p5 = layout
            .split_pane(&p4, SplitDirection::Row, sess("s5"))
            .expect("split p5");
        let _p6 = layout
            .split_pane(&p5, SplitDirection::Column, sess("s6"))
            .expect("split p6");
        assert_eq!(layout.pane_count(), MAX_SPLIT_PANES);
        assert!(
            layout
                .split_pane(&p1, SplitDirection::Column, sess("s7"))
                .is_err()
        );
    }

    #[test]
    fn close_collapses_single_child_and_preserves_size_sum() {
        let mut layout = SplitWorkspaceLayout::create_single_pane(sess("s1"));
        let p1 = layout.focused_pane_id.clone();
        let p2 = layout
            .split_pane(&p1, SplitDirection::Column, sess("s2"))
            .expect("split p2");
        let p3 = layout
            .split_pane(&p2, SplitDirection::Column, sess("s3"))
            .expect("split p3");

        assert!(layout.close_pane(&p3));
        assert_eq!(layout.pane_count(), 2);
        if let SplitLayoutNode::Split(branch) = &layout.root {
            let sum: f32 = branch.sizes.iter().sum();
            assert!((sum - 100.0).abs() < 0.01);
        } else {
            panic!("expected split root");
        }

        assert!(layout.close_pane(&p2));
        assert!(!layout.is_split());
        assert!(matches!(layout.root, SplitLayoutNode::Leaf(_)));
        assert_eq!(layout.focused_pane_id, p1);
        // Last pane cannot be closed.
        assert!(!layout.close_pane(&p1));
    }

    #[test]
    fn resize_clamps_to_min_pct_reset_evens_and_axis_fraction_handles_nesting() {
        let mut layout = SplitWorkspaceLayout::create_single_pane(sess("s1"));
        let p1 = layout.focused_pane_id.clone();
        let p2 = layout
            .split_pane(&p1, SplitDirection::Column, sess("s2"))
            .expect("split p2");
        let root_branch_id = match &layout.root {
            SplitLayoutNode::Split(b) => b.id.clone(),
            _ => panic!("expected split"),
        };

        assert!(layout.resize_branch_pair(&root_branch_id, 0, 2.0));
        if let SplitLayoutNode::Split(b) = &layout.root {
            assert!((b.sizes[0] - MIN_SPLIT_PANE_PCT).abs() < 0.01);
            assert!((b.sizes[1] - (100.0 - MIN_SPLIT_PANE_PCT)).abs() < 0.01);
        }

        // Nested column inside right child (which has width 85%).
        let _p3 = layout
            .split_pane(&p2, SplitDirection::Row, sess("s3"))
            .expect("split row");
        let _p4 = layout
            .split_pane(&p2, SplitDirection::Column, sess("s4"))
            .expect("split nested col");
        let nested_col_id = match &layout.root {
            SplitLayoutNode::Split(root_b) => match &root_b.children[1] {
                SplitLayoutNode::Split(row_b) => match &row_b.children[0] {
                    SplitLayoutNode::Split(col_b) => col_b.id.clone(),
                    _ => panic!("expected nested col"),
                },
                _ => panic!("expected row"),
            },
            _ => panic!("expected root split"),
        };
        assert!(
            (layout.branch_axis_fraction(&nested_col_id, SplitDirection::Column) - 0.85).abs()
                < 0.01
        );

        assert!(layout.reset_branch_sizes(&root_branch_id));
        if let SplitLayoutNode::Split(b) = &layout.root {
            assert!((b.sizes[0] - 50.0).abs() < 0.01);
            assert!((b.sizes[1] - 50.0).abs() < 0.01);
        }
    }

    #[test]
    fn maximize_cycle_open_session_subagent_and_prune() {
        let mut layout = SplitWorkspaceLayout::create_single_pane(sess("s1"));
        let p1 = layout.focused_pane_id.clone();
        let sub_pane = layout
            .open_or_focus_subagent("s1".to_string(), "sub-a".to_string())
            .expect("open sub-a");
        assert_eq!(layout.pane_count(), 2);
        assert_eq!(layout.focused_pane_id, sub_pane);
        assert_eq!(layout.focused_session_id().as_deref(), Some("s1"));

        // Opening second subagent of same parent reuses the existing subagent leaf.
        let reused = layout
            .open_or_focus_subagent("s1".to_string(), "sub-b".to_string())
            .expect("reuse sub pane");
        assert_eq!(reused, sub_pane);
        assert_eq!(layout.pane_count(), 2);

        // Cycle focus wraps cleanly.
        assert_eq!(layout.cycle_focus_pane(1).as_deref(), Some(p1.as_str()));
        assert_eq!(
            layout.cycle_focus_pane(-1).as_deref(),
            Some(sub_pane.as_str())
        );

        // Opening existing session focuses it instead of overwriting current pane.
        layout.open_or_focus_session("s1".to_string());
        assert_eq!(layout.focused_pane_id, p1);

        // Prune removes missing sessions and collapses back cleanly.
        let mut valid = HashSet::new();
        valid.insert("s2".to_string());
        assert!(layout.prune_missing_sessions(&valid));
        assert_eq!(layout.pane_count(), 1);

        let mut layout2 = SplitWorkspaceLayout::create_single_pane(sess("s1"));
        let a = layout2.focused_pane_id.clone();
        let b = layout2
            .split_pane(&a, SplitDirection::Column, sess("s2"))
            .expect("split b");
        assert!(layout2.maximize_pane(&b));
        assert!(!layout2.is_split());
        assert_eq!(layout2.focused_session_id().as_deref(), Some("s2"));
    }

    #[test]
    fn manager_evicts_lru_projects_and_roundtrips_sqlite() {
        let dir = TempDir::new("mgr");
        let store = SettingsStore::open(dir.path().join("state.db")).expect("open store");
        let mut mgr = SplitWorkspaceManager::load_from_store(&store);

        for i in 0..25 {
            let scope = SplitScopeKey::from_selected_project(Some(&format!("proj-{i}")));
            let layout = SplitWorkspaceLayout::create_single_pane(sess(&format!("s-{i}")));
            mgr.set_scope_layout(&scope, layout, 1_000 + i as i64);
        }
        assert_eq!(
            mgr.layouts_by_scope.projects.len(),
            MAX_PERSISTED_PROJECT_LAYOUTS
        );
        assert!(!mgr.layouts_by_scope.projects.contains_key("proj-0"));
        assert!(mgr.layouts_by_scope.projects.contains_key("proj-24"));

        mgr.save_to_store(&store).expect("save split layouts");
        let reloaded = SplitWorkspaceManager::load_from_store(&store);
        assert_eq!(
            reloaded.layouts_by_scope.projects.len(),
            MAX_PERSISTED_PROJECT_LAYOUTS
        );
        assert!(
            reloaded
                .layout_for_scope(&SplitScopeKey::Project("proj-24".to_string()))
                .is_some()
        );

        // Corrupted / mismatched sizes & stale focus recover cleanly.
        let malformed = r#"{
            "version": 1,
            "inbox": {
                "updatedAtMs": 5000,
                "layout": {
                    "focusedPaneId": "nonexistent",
                    "root": {
                        "kind": "split",
                        "id": "b1",
                        "direction": "column",
                        "sizes": [-5.0],
                        "children": [
                            { "kind": "leaf", "id": "p1", "target": { "type": "session", "sessionId": "s1" } },
                            { "kind": "split", "id": "b2", "direction": "row", "sizes": [100.0], "children": [
                                { "kind": "leaf", "id": "p2", "target": { "type": "session", "sessionId": "s2" } }
                            ]},
                            { "kind": "split", "id": "empty", "direction": "row", "sizes": [], "children": [] }
                        ]
                    }
                }
            },
            "projects": {}
        }"#;
        store
            .set_kv(
                SPLIT_LAYOUTS_SETTING_BUCKET,
                SPLIT_LAYOUTS_SETTING_KEY,
                malformed,
            )
            .expect("write malformed layout");
        let recovered = SplitWorkspaceManager::load_from_store(&store);
        let inbox = recovered
            .layout_for_scope(&SplitScopeKey::Inbox)
            .expect("recovered inbox layout");
        assert_eq!(inbox.pane_count(), 2);
        assert_eq!(inbox.focused_pane_id, "p1");
        if let SplitLayoutNode::Split(branch) = &inbox.root {
            assert_eq!(branch.sizes.len(), 2);
            let sum: f32 = branch.sizes.iter().sum();
            assert!((sum - 100.0).abs() < 0.01);
            assert!((branch.sizes[0] - 50.0).abs() < 0.01);
        } else {
            panic!("expected split root");
        }
    }

    #[test]
    fn contains_session_checks_all_leaf_targets() {
        let mut layout = SplitWorkspaceLayout::create_single_pane(SplitLeafTarget::Session {
            session_id: "s1".to_string(),
        });
        assert!(layout.contains_session("s1"));
        assert!(!layout.contains_session("s2"));

        let root_id = layout.focused_pane_id.clone();
        layout
            .split_pane(
                &root_id,
                SplitDirection::Column,
                SplitLeafTarget::Session {
                    session_id: "s2".to_string(),
                },
            )
            .expect("split s2");
        assert!(layout.contains_session("s1"));
        assert!(layout.contains_session("s2"));
        assert!(!layout.contains_session("s3"));

        let p2 = layout.focused_pane_id.clone();
        layout
            .split_pane(
                &p2,
                SplitDirection::Row,
                SplitLeafTarget::Subagent {
                    parent_session_id: "s1".to_string(),
                    subagent_id: "sub1".to_string(),
                },
            )
            .expect("split subagent");
        assert!(!layout.contains_session("sub1"));
    }
}
