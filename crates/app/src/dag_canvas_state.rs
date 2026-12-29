//! Pure state, layout geometry, hit-testing, and wire validation for the Desktop GPUI
//! DAG Node Graph Canvas. Separated from GPUI rendering so all math can be unit-tested fast
//! without a GPU context.

use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;

use agent_desk_core::feature::{Feature, FeatureTask, FeatureTaskStatus};
use agent_desk_core::workflow::{
    WorkflowNodeLayout, WorkflowStepKind, WorkflowStepSpec, compute_waves,
};

/// Fixed visual width of a DAG node card in canvas units.
pub const NODE_WIDTH: f32 = 228.0;
/// Fixed visual height of a DAG node card in canvas units.
pub const NODE_HEIGHT: f32 = 90.0;
/// Horizontal spacing between consecutive wave columns in auto-layout.
pub const WAVE_GAP_X: f32 = 288.0;
/// Vertical spacing between nodes within the same wave column in auto-layout.
pub const NODE_GAP_Y: f32 = 122.0;
/// Minimum allowed canvas zoom factor.
pub const MIN_ZOOM: f32 = 0.35;
/// Maximum allowed canvas zoom factor.
pub const MAX_ZOOM: f32 = 2.0;

const AUTO_LAYOUT_MARGIN_X: f32 = 40.0;
const AUTO_LAYOUT_MARGIN_Y: f32 = 40.0;
const DRAG_THRESHOLD_PX: f32 = 3.0;

/// Visual representation of a single [`FeatureTask`] node on the DAG canvas.
#[derive(Debug, Clone, PartialEq)]
pub struct DagCanvasNode {
    pub task_id: String,
    pub title: String,
    pub status: FeatureTaskStatus,
    pub agent_label: String,
    pub wave_index: usize,
    pub x: f32,
    pub y: f32,
    pub depends_on: Vec<String>,
}

/// Directed dependency edge rendered between two nodes on the DAG canvas.
#[derive(Debug, Clone, PartialEq)]
pub struct DagCanvasEdge {
    pub from_id: String,
    pub to_id: String,
    pub from_x: f32,
    pub from_y: f32,
    pub to_x: f32,
    pub to_y: f32,
    /// True for synthesized sequential edges shown when all tasks have empty `depends_on`
    /// (matching legacy sequential execution in `compute_waves`).
    pub implicit: bool,
}

/// Active pointer drag state for moving a single node card.
#[derive(Debug, Clone, PartialEq)]
pub struct DragNodeState {
    pub task_id: String,
    pub start_cursor_x: f32,
    pub start_cursor_y: f32,
    pub start_node_x: f32,
    pub start_node_y: f32,
    pub was_selected: bool,
    pub moved: bool,
}

/// Active pointer drag state for panning the canvas background.
#[derive(Debug, Clone, PartialEq)]
pub struct PanDragState {
    pub start_cursor_x: f32,
    pub start_cursor_y: f32,
    pub start_pan_x: f32,
    pub start_pan_y: f32,
    pub moved: bool,
}

/// Active drag state for creating a new dependency wire from an output port.
#[derive(Debug, Clone, PartialEq)]
pub struct WireDragState {
    pub from_id: String,
    pub cursor_canvas_x: f32,
    pub cursor_canvas_y: f32,
    pub hover_target_id: Option<String>,
    pub valid: bool,
    pub validation_error: Option<String>,
}

/// Pure, GPU-free state container for the Feature DAG Node Graph Canvas.
#[derive(Debug, Clone, PartialEq)]
pub struct DagCanvasState {
    pub nodes: Vec<DagCanvasNode>,
    pub edges: Vec<DagCanvasEdge>,
    pub pan_x: f32,
    pub pan_y: f32,
    pub zoom: f32,
    pub selected_task_id: Option<String>,
    pub dragging_node: Option<DragNodeState>,
    pub panning: Option<PanDragState>,
    pub connecting_wire: Option<WireDragState>,
    pub selected_edge: Option<(String, String)>,
    pub error_banner: Option<String>,
    /// Last painted stage bounds `(origin_x, origin_y, width, height)` in window coordinates.
    pub stage_bounds: Rc<Cell<(f32, f32, f32, f32)>>,
}

impl Default for DagCanvasState {
    fn default() -> Self {
        Self {
            nodes: Vec::new(),
            edges: Vec::new(),
            pan_x: 0.0,
            pan_y: 0.0,
            zoom: 1.0,
            selected_task_id: None,
            dragging_node: None,
            panning: None,
            connecting_wire: None,
            selected_edge: None,
            error_banner: None,
            stage_bounds: Rc::new(Cell::new((0.0, 0.0, 0.0, 0.0))),
        }
    }
}

impl DagCanvasState {
    /// Builds canvas nodes and edges from `feature`, applying deterministic wave auto-layout to
    /// any task whose saved `layout` is `None`.
    #[cfg(test)]
    pub fn from_feature(feature: &Feature) -> Self {
        let mut state = Self::default();
        state.sync_from_feature(feature);
        state
    }

    /// Synchronizes nodes and edges from `feature` while preserving pan, zoom, selection, and
    /// any active drag state (so live refreshes never jump a node under the user's cursor).
    pub fn sync_from_feature(&mut self, feature: &Feature) {
        let waves = compute_task_waves(&feature.tasks);
        let mut wave_lookup: HashMap<usize, usize> = HashMap::new();
        let mut auto_positions: HashMap<usize, (f32, f32)> = HashMap::new();

        for (wave_idx, indices) in waves.iter().enumerate() {
            for (row_idx, &task_idx) in indices.iter().enumerate() {
                wave_lookup.insert(task_idx, wave_idx);
                let x = AUTO_LAYOUT_MARGIN_X + (wave_idx as f32) * WAVE_GAP_X;
                let y = AUTO_LAYOUT_MARGIN_Y + (row_idx as f32) * NODE_GAP_Y;
                auto_positions.insert(task_idx, (x, y));
            }
        }

        let dragged_pos = self.dragging_node.as_ref().and_then(|drag| {
            self.nodes
                .iter()
                .find(|n| n.task_id == drag.task_id)
                .map(|n| (n.task_id.clone(), (n.x, n.y)))
        });

        self.nodes = feature
            .tasks
            .iter()
            .enumerate()
            .map(|(idx, task)| {
                let (default_x, default_y) = auto_positions
                    .get(&idx)
                    .copied()
                    .unwrap_or((AUTO_LAYOUT_MARGIN_X, AUTO_LAYOUT_MARGIN_Y));
                let (x, y) = if let Some((ref drag_id, (dx, dy))) = dragged_pos
                    && drag_id == &task.id
                {
                    (dx, dy)
                } else if let Some(ref saved) = task.layout {
                    (saved.x as f32, saved.y as f32)
                } else {
                    (default_x, default_y)
                };

                let agent_label = task
                    .agent_type
                    .as_ref()
                    .unwrap_or(&feature.default_agent)
                    .as_str()
                    .to_string();

                DagCanvasNode {
                    task_id: task.id.clone(),
                    title: task.title.clone(),
                    status: task.status,
                    agent_label,
                    wave_index: wave_lookup.get(&idx).copied().unwrap_or(0),
                    x,
                    y,
                    depends_on: task.depends_on.clone(),
                }
            })
            .collect();

        if let Some(ref selected_id) = self.selected_task_id
            && !self.nodes.iter().any(|n| &n.task_id == selected_id)
        {
            self.selected_task_id = None;
        }

        self.rebuild_edges();

        if let Some((ref from_id, ref to_id)) = self.selected_edge
            && !self
                .edges
                .iter()
                .any(|e| &e.from_id == from_id && &e.to_id == to_id)
        {
            self.selected_edge = None;
        }
    }

    /// Recomputes every node's position from wave topology, ignoring saved coordinates.
    pub fn auto_layout(&mut self, feature: &Feature) {
        let waves = compute_task_waves(&feature.tasks);
        let mut id_pos: HashMap<String, (usize, f32, f32)> = HashMap::new();
        for (wave_idx, indices) in waves.iter().enumerate() {
            for (row_idx, &task_idx) in indices.iter().enumerate() {
                if let Some(task) = feature.tasks.get(task_idx) {
                    let x = AUTO_LAYOUT_MARGIN_X + (wave_idx as f32) * WAVE_GAP_X;
                    let y = AUTO_LAYOUT_MARGIN_Y + (row_idx as f32) * NODE_GAP_Y;
                    id_pos.insert(task.id.clone(), (wave_idx, x, y));
                }
            }
        }
        for node in &mut self.nodes {
            if let Some(&(wave_idx, x, y)) = id_pos.get(&node.task_id) {
                node.wave_index = wave_idx;
                node.x = x;
                node.y = y;
            }
        }
        self.rebuild_edges();
        self.error_banner = None;
    }

    /// Rebuilds visual edges from each node's `depends_on` list and current coordinates.
    pub fn rebuild_edges(&mut self) {
        let node_centers: HashMap<&str, (f32, f32)> = self
            .nodes
            .iter()
            .map(|n| (n.task_id.as_str(), (n.x, n.y)))
            .collect();

        let mut edges = Vec::new();
        let is_legacy_sequential =
            self.nodes.len() > 1 && self.nodes.iter().all(|n| n.depends_on.is_empty());
        if is_legacy_sequential {
            for pair in self.nodes.windows(2) {
                let prev = &pair[0];
                let next = &pair[1];
                edges.push(DagCanvasEdge {
                    from_id: prev.task_id.clone(),
                    to_id: next.task_id.clone(),
                    from_x: prev.x + NODE_WIDTH,
                    from_y: prev.y + NODE_HEIGHT * 0.5,
                    to_x: next.x,
                    to_y: next.y + NODE_HEIGHT * 0.5,
                    implicit: true,
                });
            }
        } else {
            for node in &self.nodes {
                let to_x = node.x;
                let to_y = node.y + NODE_HEIGHT * 0.5;
                for parent_id in &node.depends_on {
                    if let Some(&(px, py)) = node_centers.get(parent_id.as_str()) {
                        edges.push(DagCanvasEdge {
                            from_id: parent_id.clone(),
                            to_id: node.task_id.clone(),
                            from_x: px + NODE_WIDTH,
                            from_y: py + NODE_HEIGHT * 0.5,
                            to_x,
                            to_y,
                            implicit: false,
                        });
                    }
                }
            }
        }
        self.edges = edges;
    }

    /// Converts screen-space coordinates relative to the canvas viewport into canvas coordinates.
    pub fn screen_to_canvas(&self, sx: f32, sy: f32) -> (f32, f32) {
        let z = self.zoom.clamp(MIN_ZOOM, MAX_ZOOM);
        ((sx - self.pan_x) / z, (sy - self.pan_y) / z)
    }

    /// Converts canvas-space coordinates into screen-space coordinates relative to the viewport.
    pub fn canvas_to_screen(&self, cx: f32, cy: f32) -> (f32, f32) {
        let z = self.zoom.clamp(MIN_ZOOM, MAX_ZOOM);
        (cx * z + self.pan_x, cy * z + self.pan_y)
    }

    /// Updates zoom level clamped to [`MIN_ZOOM`]..=[`MAX_ZOOM`] while keeping the canvas point
    /// under `(anchor_sx, anchor_sy)` fixed on screen.
    pub fn set_zoom_around(&mut self, next_zoom: f32, anchor_sx: f32, anchor_sy: f32) {
        let (cx, cy) = self.screen_to_canvas(anchor_sx, anchor_sy);
        self.zoom = next_zoom.clamp(MIN_ZOOM, MAX_ZOOM);
        self.pan_x = anchor_sx - cx * self.zoom;
        self.pan_y = anchor_sy - cy * self.zoom;
    }

    /// Converts window-space coordinates to coordinates local to the canvas stage viewport.
    pub fn window_to_stage(&self, wx: f32, wy: f32) -> (f32, f32) {
        let (ox, oy, _, _) = self.stage_bounds.get();
        (wx - ox, wy - oy)
    }

    /// Returns the last painted stage viewport size `(width, height)`.
    pub fn stage_size(&self) -> (f32, f32) {
        let (_, _, w, h) = self.stage_bounds.get();
        (w, h)
    }

    /// Shifts the viewport pan by `(dx, dy)` screen pixels.
    pub fn pan_by(&mut self, dx: f32, dy: f32) {
        self.pan_x += dx;
        self.pan_y += dy;
    }

    /// Fits all nodes cleanly inside the given viewport dimensions with balanced padding.
    pub fn fit_to_view(&mut self, viewport_w: f32, viewport_h: f32) {
        if self.nodes.is_empty() || viewport_w <= 1.0 || viewport_h <= 1.0 {
            self.reset_view();
            return;
        }
        let mut min_x = f32::MAX;
        let mut min_y = f32::MAX;
        let mut max_x = f32::MIN;
        let mut max_y = f32::MIN;
        for node in &self.nodes {
            min_x = min_x.min(node.x);
            min_y = min_y.min(node.y);
            max_x = max_x.max(node.x + NODE_WIDTH);
            max_y = max_y.max(node.y + NODE_HEIGHT);
        }
        let content_w = (max_x - min_x).max(1.0);
        let content_h = (max_y - min_y).max(1.0);
        let pad = 36.0;
        let avail_w = (viewport_w - pad * 2.0).max(80.0);
        let avail_h = (viewport_h - pad * 2.0).max(80.0);
        let zoom = (avail_w / content_w)
            .min(avail_h / content_h)
            .clamp(MIN_ZOOM, 1.0);
        self.zoom = zoom;
        self.pan_x = (viewport_w - content_w * zoom) * 0.5 - min_x * zoom;
        self.pan_y = (viewport_h - content_h * zoom) * 0.5 - min_y * zoom;
    }

    /// Closes the node inspector by clearing the selected task.
    pub fn clear_selection(&mut self) {
        self.selected_task_id = None;
        self.selected_edge = None;
    }

    /// Starts panning the canvas background from screen cursor `(cursor_sx, cursor_sy)`.
    pub fn begin_pan(&mut self, cursor_sx: f32, cursor_sy: f32) {
        self.panning = Some(PanDragState {
            start_cursor_x: cursor_sx,
            start_cursor_y: cursor_sy,
            start_pan_x: self.pan_x,
            start_pan_y: self.pan_y,
            moved: false,
        });
    }

    /// Updates canvas pan offset from screen cursor `(cursor_sx, cursor_sy)`.
    pub fn update_pan(&mut self, cursor_sx: f32, cursor_sy: f32) -> bool {
        let Some(ref mut pan) = self.panning else {
            return false;
        };
        let dx = cursor_sx - pan.start_cursor_x;
        let dy = cursor_sy - pan.start_cursor_y;
        if dx.abs() > DRAG_THRESHOLD_PX || dy.abs() > DRAG_THRESHOLD_PX {
            pan.moved = true;
        }
        self.pan_x = pan.start_pan_x + dx;
        self.pan_y = pan.start_pan_y + dy;
        true
    }

    /// Finishes the active canvas pan, returning `true` if the user actually dragged the canvas.
    pub fn finish_pan(&mut self) -> bool {
        self.panning.take().is_some_and(|pan| pan.moved)
    }

    /// Resets pan and zoom back to the default origin.
    pub fn reset_view(&mut self) {
        self.pan_x = 0.0;
        self.pan_y = 0.0;
        self.zoom = 1.0;
    }

    /// Starts dragging the node identified by `task_id` from screen cursor `(cursor_sx, cursor_sy)`.
    pub fn begin_node_drag(&mut self, task_id: &str, cursor_sx: f32, cursor_sy: f32) {
        if let Some(node) = self.nodes.iter().find(|n| n.task_id == task_id) {
            let was_selected = self.selected_task_id.as_deref() == Some(task_id);
            self.selected_task_id = Some(task_id.to_string());
            self.selected_edge = None;
            self.panning = None;
            self.dragging_node = Some(DragNodeState {
                task_id: task_id.to_string(),
                start_cursor_x: cursor_sx,
                start_cursor_y: cursor_sy,
                start_node_x: node.x,
                start_node_y: node.y,
                was_selected,
                moved: false,
            });
        }
    }

    /// Updates the dragged node position based on current screen cursor `(cursor_sx, cursor_sy)`.
    pub fn update_node_drag(&mut self, cursor_sx: f32, cursor_sy: f32) -> bool {
        let Some(ref mut drag) = self.dragging_node else {
            return false;
        };
        let z = self.zoom.clamp(MIN_ZOOM, MAX_ZOOM);
        let raw_dx = cursor_sx - drag.start_cursor_x;
        let raw_dy = cursor_sy - drag.start_cursor_y;
        if raw_dx.abs() > DRAG_THRESHOLD_PX || raw_dy.abs() > DRAG_THRESHOLD_PX {
            drag.moved = true;
        }
        let dx = raw_dx / z;
        let dy = raw_dy / z;
        let target_id = drag.task_id.clone();
        let next_x = (drag.start_node_x + dx).max(0.0);
        let next_y = (drag.start_node_y + dy).max(0.0);
        if let Some(node) = self.nodes.iter_mut().find(|n| n.task_id == target_id) {
            node.x = next_x;
            node.y = next_y;
            self.rebuild_edges();
            return true;
        }
        false
    }

    /// Finishes the active node drag, toggling off selection if an already-selected node was
    /// clicked without dragging, or returning `(task_id, layout)` when the node actually moved.
    pub fn finish_node_drag(&mut self) -> Option<(String, WorkflowNodeLayout)> {
        let drag = self.dragging_node.take()?;
        if !drag.moved {
            if drag.was_selected {
                self.selected_task_id = None;
            }
            return None;
        }
        let node = self.nodes.iter().find(|n| n.task_id == drag.task_id)?;
        Some((
            drag.task_id,
            WorkflowNodeLayout {
                x: node.x.round() as i32,
                y: node.y.round() as i32,
            },
        ))
    }

    /// Starts dragging a new dependency wire from `from_id`'s output port.
    pub fn begin_wire_drag(&mut self, from_id: &str) {
        if let Some(node) = self.nodes.iter().find(|n| n.task_id == from_id) {
            self.selected_edge = None;
            self.error_banner = None;
            self.connecting_wire = Some(WireDragState {
                from_id: from_id.to_string(),
                cursor_canvas_x: node.x + NODE_WIDTH,
                cursor_canvas_y: node.y + NODE_HEIGHT * 0.5,
                hover_target_id: None,
                valid: true,
                validation_error: None,
            });
        }
    }

    /// Validates whether adding dependency `from_id -> to_id` is allowed (no self-loop,
    /// duplicate, missing node, or cycle).
    pub fn can_connect_wire(&self, from_id: &str, to_id: &str) -> Result<(), String> {
        if from_id == to_id {
            return Err("Cannot connect a task to itself".to_string());
        }
        let Some(target) = self.nodes.iter().find(|n| n.task_id == to_id) else {
            return Err(format!("Target task '{to_id}' not found"));
        };
        if !self.nodes.iter().any(|n| n.task_id == from_id) {
            return Err(format!("Source task '{from_id}' not found"));
        }
        if target.depends_on.iter().any(|d| d == from_id) {
            return Err("Dependency already exists".to_string());
        }

        // Check if `from_id` already transitively depends on `to_id`. If so, adding
        // `from_id -> to_id` would create a cycle.
        let deps_map: HashMap<&str, &[String]> = self
            .nodes
            .iter()
            .map(|n| (n.task_id.as_str(), n.depends_on.as_slice()))
            .collect();
        let mut queue = VecDeque::new();
        let mut visited = HashSet::new();
        queue.push_back(from_id);
        visited.insert(from_id);

        while let Some(curr) = queue.pop_front() {
            if let Some(parents) = deps_map.get(curr) {
                for parent in *parents {
                    if parent == to_id {
                        return Err(
                            "Cannot connect: this would create a dependency cycle".to_string()
                        );
                    }
                    if visited.insert(parent.as_str()) {
                        queue.push_back(parent.as_str());
                    }
                }
            }
        }
        Ok(())
    }

    /// Updates the in-flight wire drag cursor position in canvas space and validates any hovered
    /// input port.
    pub fn update_wire_drag(&mut self, cursor_sx: f32, cursor_sy: f32) {
        if self.connecting_wire.is_none() {
            return;
        }
        let (cx, cy) = self.screen_to_canvas(cursor_sx, cursor_sy);
        let hover_target = self.find_node_at(cx, cy).map(|n| n.task_id.clone());
        let from_id = self
            .connecting_wire
            .as_ref()
            .map(|w| w.from_id.clone())
            .unwrap_or_default();
        let (valid, validation_error) = match hover_target.as_deref() {
            Some(target_id) => match self.can_connect_wire(&from_id, target_id) {
                Ok(()) => (true, None),
                Err(msg) => (false, Some(msg)),
            },
            None => (true, None),
        };
        if let Some(ref mut wire) = self.connecting_wire {
            wire.cursor_canvas_x = cx;
            wire.cursor_canvas_y = cy;
            wire.hover_target_id = hover_target;
            wire.valid = valid;
            wire.validation_error = validation_error;
        }
    }

    /// Commits or cancels the active wire drag, returning `Some(Ok((from_id, to_id)))` for a
    /// valid new dependency edge, `Some(Err(reason))` if invalid, or `None` if released on empty
    /// canvas space.
    pub fn finish_wire_drag(&mut self) -> Option<Result<(String, String), String>> {
        let wire = self.connecting_wire.take()?;
        let target_id = wire.hover_target_id?;
        match self.can_connect_wire(&wire.from_id, &target_id) {
            Ok(()) => {
                self.error_banner = None;
                Some(Ok((wire.from_id, target_id)))
            }
            Err(err) => {
                self.error_banner = Some(err.clone());
                Some(Err(err))
            }
        }
    }

    /// Finds the topmost node whose rectangle contains canvas point `(cx, cy)`.
    pub fn find_node_at(&self, cx: f32, cy: f32) -> Option<&DagCanvasNode> {
        self.nodes
            .iter()
            .rev()
            .find(|n| cx >= n.x && cx <= n.x + NODE_WIDTH && cy >= n.y && cy <= n.y + NODE_HEIGHT)
    }

    /// Hit-tests all cubic Bezier dependency edges against canvas point `(cx, cy)`.
    pub fn hit_test_edge(&self, cx: f32, cy: f32, tolerance: f32) -> Option<(String, String)> {
        let tol_sq = tolerance * tolerance;
        for edge in &self.edges {
            if edge.implicit {
                continue;
            }
            let pts = bezier_points(edge, 24);
            for window in pts.windows(2) {
                let (ax, ay) = window[0];
                let (bx, by) = window[1];
                if point_to_segment_dist_sq(cx, cy, ax, ay, bx, by) <= tol_sq {
                    return Some((edge.from_id.clone(), edge.to_id.clone()));
                }
            }
        }
        None
    }

    /// Returns the output port center of `task_id` in canvas space.
    pub fn output_port_pos(&self, task_id: &str) -> Option<(f32, f32)> {
        let node = self.nodes.iter().find(|n| n.task_id == task_id)?;
        Some((node.x + NODE_WIDTH, node.y + NODE_HEIGHT * 0.5))
    }
}

/// Returns `(trimmed_points, tangent_unit)` after pulling the end of `points` back by `inset`
/// along the polyline so arrowheads stop cleanly at a target port's outer border instead of
/// colliding with the port circle.
pub fn trim_polyline_end(points: &[(f32, f32)], inset: f32) -> (Vec<(f32, f32)>, (f32, f32)) {
    if points.len() < 2 {
        return (points.to_vec(), (1.0, 0.0));
    }
    let last_idx = points.len() - 1;
    let fallback_dx = points[last_idx].0 - points[last_idx - 1].0;
    let fallback_dy = points[last_idx].1 - points[last_idx - 1].1;
    let fallback_len = (fallback_dx * fallback_dx + fallback_dy * fallback_dy).sqrt();
    let fallback_tangent = if fallback_len > 0.001 {
        (fallback_dx / fallback_len, fallback_dy / fallback_len)
    } else {
        (1.0, 0.0)
    };

    if inset <= 0.0 {
        return (points.to_vec(), fallback_tangent);
    }

    let mut remaining = inset;
    let mut i = last_idx;
    while i > 0 {
        let (ax, ay) = points[i - 1];
        let (bx, by) = points[i];
        let dx = bx - ax;
        let dy = by - ay;
        let seg_len = (dx * dx + dy * dy).sqrt();
        if seg_len <= 0.001 {
            i -= 1;
            continue;
        }
        if seg_len >= remaining {
            let t = (seg_len - remaining) / seg_len;
            let tip = (ax + dx * t, ay + dy * t);
            let mut out = points[..i].to_vec();
            out.push(tip);
            if out.len() == 1 {
                out.insert(0, points[0]);
            }
            return (out, (dx / seg_len, dy / seg_len));
        }
        remaining -= seg_len;
        i -= 1;
    }

    (vec![points[0], points[0]], fallback_tangent)
}

/// Visual priority for painting DAG dependency edges so active wires always render above muted
/// background wires.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum EdgePaintPriority {
    Normal = 0,
    Connected = 1,
    Selected = 2,
}

/// Computes the paint priority for `edge` given the currently selected edge and task node.
pub fn edge_paint_priority(
    edge: &DagCanvasEdge,
    selected_edge: Option<&(String, String)>,
    selected_task_id: Option<&str>,
) -> EdgePaintPriority {
    if selected_edge.is_some_and(|(f, t)| f == &edge.from_id && t == &edge.to_id) {
        EdgePaintPriority::Selected
    } else if selected_task_id.is_some_and(|sid| sid == edge.from_id || sid == edge.to_id) {
        EdgePaintPriority::Connected
    } else {
        EdgePaintPriority::Normal
    }
}

/// Samples a smooth horizontal cubic Bezier curve between `edge.from_*` and `edge.to_*`.
pub fn bezier_points(edge: &DagCanvasEdge, segments: usize) -> Vec<(f32, f32)> {
    let steps = segments.max(1);
    let span_x = edge.to_x - edge.from_x;
    let abs_dy = (edge.to_y - edge.from_y).abs();
    // Blend horizontal span with vertical fan-out distance so tall fan-out curves stay smooth
    // without kinking vertically near the ports.
    let dx = (span_x.abs() * 0.5 + (abs_dy * 0.08).min(28.0)).max(52.0);
    let c1x = edge.from_x + dx;
    let c1y = edge.from_y;
    let c2x = edge.to_x - dx;
    let c2y = edge.to_y;

    let mut out = Vec::with_capacity(steps.saturating_add(1));
    for i in 0..=steps {
        let t = (i as f32) / (steps as f32);
        let u = 1.0 - t;
        let x = u * u * u * edge.from_x
            + 3.0 * u * u * t * c1x
            + 3.0 * u * t * t * c2x
            + t * t * t * edge.to_x;
        let y = u * u * u * edge.from_y
            + 3.0 * u * u * t * c1y
            + 3.0 * u * t * t * c2y
            + t * t * t * edge.to_y;
        out.push((x, y));
    }
    out
}

fn point_to_segment_dist_sq(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let abx = bx - ax;
    let aby = by - ay;
    let len_sq = abx * abx + aby * aby;
    if len_sq <= f32::EPSILON {
        let dx = px - ax;
        let dy = py - ay;
        return dx * dx + dy * dy;
    }
    let t = (((px - ax) * abx + (py - ay) * aby) / len_sq).clamp(0.0, 1.0);
    let cx = ax + t * abx;
    let cy = ay + t * aby;
    let dx = px - cx;
    let dy = py - cy;
    dx * dx + dy * dy
}

fn compute_task_waves(tasks: &[FeatureTask]) -> Vec<Vec<usize>> {
    if tasks.is_empty() {
        return Vec::new();
    }
    let specs: Vec<WorkflowStepSpec> = tasks
        .iter()
        .map(|task| WorkflowStepSpec {
            id: task.id.clone(),
            title: task.title.clone(),
            kind: WorkflowStepKind::AgentPrompt,
            depends_on: task.depends_on.clone(),
            ..Default::default()
        })
        .collect();
    compute_waves(&specs).unwrap_or_else(|_| (0..tasks.len()).map(|i| vec![i]).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_desk_core::models::AgentType;

    fn make_task(id: &str, deps: &[&str], layout: Option<WorkflowNodeLayout>) -> FeatureTask {
        FeatureTask {
            id: id.to_string(),
            title: format!("Task {id}"),
            depends_on: deps.iter().map(|s| (*s).to_string()).collect(),
            layout,
            agent_type: Some(AgentType::Codex),
            ..Default::default()
        }
    }

    fn make_feature(tasks: Vec<FeatureTask>) -> Feature {
        Feature {
            id: "feat-1".to_string(),
            title: "DAG Test".to_string(),
            default_agent: AgentType::Antigravity,
            tasks,
            ..Default::default()
        }
    }

    #[test]
    fn test_auto_layout_positions_parallel_waves_without_overlap() {
        let feature = make_feature(vec![
            make_task("a", &[], None),
            make_task("b", &[], None),
            make_task("c", &["a", "b"], None),
        ]);
        let state = DagCanvasState::from_feature(&feature);
        assert_eq!(state.nodes.len(), 3);
        assert_eq!(state.edges.len(), 2);

        let a = state.nodes.iter().find(|n| n.task_id == "a").unwrap();
        let b = state.nodes.iter().find(|n| n.task_id == "b").unwrap();
        let c = state.nodes.iter().find(|n| n.task_id == "c").unwrap();
        assert_eq!(a.wave_index, 0);
        assert_eq!(b.wave_index, 0);
        assert_eq!(c.wave_index, 1);
        assert_eq!(a.x, b.x);
        assert!((b.y - a.y) >= NODE_HEIGHT);
        assert!((c.x - a.x) >= NODE_WIDTH);
    }

    #[test]
    fn test_from_feature_preserves_saved_layout_coordinates() {
        let feature = make_feature(vec![
            make_task("a", &[], Some(WorkflowNodeLayout { x: 500, y: 260 })),
            make_task("b", &[], None),
        ]);
        let state = DagCanvasState::from_feature(&feature);
        let a = state.nodes.iter().find(|n| n.task_id == "a").unwrap();
        assert_eq!(a.x, 500.0);
        assert_eq!(a.y, 260.0);
    }

    #[test]
    fn test_screen_canvas_round_trip_with_zoom_and_pan() {
        let mut state = DagCanvasState {
            pan_x: 120.0,
            pan_y: -45.0,
            ..Default::default()
        };
        state.set_zoom_around(1.5, 300.0, 200.0);
        let (cx, cy) = state.screen_to_canvas(412.5, 188.0);
        let (sx, sy) = state.canvas_to_screen(cx, cy);
        assert!((sx - 412.5).abs() < 0.01);
        assert!((sy - 188.0).abs() < 0.01);

        state.set_zoom_around(9.0, 0.0, 0.0);
        assert_eq!(state.zoom, MAX_ZOOM);
        state.set_zoom_around(0.1, 0.0, 0.0);
        assert_eq!(state.zoom, MIN_ZOOM);
    }

    #[test]
    fn test_can_connect_wire_blocks_self_loop_and_cycle() {
        let feature = make_feature(vec![
            make_task("a", &[], None),
            make_task("b", &["a"], None),
            make_task("c", &["b"], None),
        ]);
        let state = DagCanvasState::from_feature(&feature);

        assert!(state.can_connect_wire("a", "a").is_err());
        assert!(state.can_connect_wire("c", "a").is_err());
        assert!(state.can_connect_wire("a", "b").is_err());
        assert!(state.can_connect_wire("a", "c").is_ok());
    }

    #[test]
    fn test_hit_test_edge_selects_curve_midpoint_and_misses_far_point() {
        let feature = make_feature(vec![
            make_task("a", &[], Some(WorkflowNodeLayout { x: 40, y: 100 })),
            make_task("b", &["a"], Some(WorkflowNodeLayout { x: 360, y: 100 })),
        ]);
        let state = DagCanvasState::from_feature(&feature);
        let mid_x = (40.0 + NODE_WIDTH + 360.0) * 0.5;
        let mid_y = 100.0 + NODE_HEIGHT * 0.5;

        assert_eq!(
            state.hit_test_edge(mid_x, mid_y, 8.0),
            Some(("a".to_string(), "b".to_string()))
        );
        assert_eq!(state.hit_test_edge(mid_x, mid_y + 120.0, 8.0), None);
    }

    #[test]
    fn test_node_drag_updates_coordinates_and_emits_layout() {
        let feature = make_feature(vec![make_task(
            "a",
            &[],
            Some(WorkflowNodeLayout { x: 100, y: 100 }),
        )]);
        let mut state = DagCanvasState::from_feature(&feature);
        state.begin_node_drag("a", 150.0, 140.0);
        assert!(state.update_node_drag(210.0, 190.0));
        let emitted = state.finish_node_drag();
        assert_eq!(
            emitted,
            Some(("a".to_string(), WorkflowNodeLayout { x: 160, y: 150 }))
        );
    }

    #[test]
    fn test_clicking_selected_node_without_moving_toggles_inspector_off() {
        let feature = make_feature(vec![make_task(
            "a",
            &[],
            Some(WorkflowNodeLayout { x: 100, y: 100 }),
        )]);
        let mut state = DagCanvasState::from_feature(&feature);
        // First click selects the node.
        state.begin_node_drag("a", 150.0, 140.0);
        assert_eq!(state.finish_node_drag(), None);
        assert_eq!(state.selected_task_id.as_deref(), Some("a"));

        // Second click without drag deselects (hides inspector).
        state.begin_node_drag("a", 150.0, 140.0);
        assert_eq!(state.finish_node_drag(), None);
        assert_eq!(state.selected_task_id, None);
    }

    #[test]
    fn test_canvas_pan_drag_updates_offsets_and_reports_moved() {
        let mut state = DagCanvasState {
            pan_x: 10.0,
            pan_y: 20.0,
            ..Default::default()
        };
        state.begin_pan(100.0, 100.0);
        assert!(state.update_pan(145.0, 130.0));
        assert_eq!(state.pan_x, 55.0);
        assert_eq!(state.pan_y, 50.0);
        assert!(state.finish_pan());
    }

    #[test]
    fn test_fit_to_view_centers_and_scales_nodes_inside_viewport() {
        let feature = make_feature(vec![
            make_task("a", &[], None),
            make_task("b", &["a"], None),
            make_task("c", &["b"], None),
            make_task("d", &["c"], None),
        ]);
        let mut state = DagCanvasState::from_feature(&feature);
        state.fit_to_view(800.0, 460.0);
        assert!(state.zoom >= MIN_ZOOM && state.zoom <= 1.0);
        for node in &state.nodes {
            let (sx, sy) = state.canvas_to_screen(node.x, node.y);
            let (ex, ey) = state.canvas_to_screen(node.x + NODE_WIDTH, node.y + NODE_HEIGHT);
            assert!(sx >= 0.0 && sy >= 0.0);
            assert!(ex <= 800.0 && ey <= 460.0);
        }
    }

    #[test]
    fn test_trim_polyline_end_pulls_tip_back_by_inset_with_tangent() {
        let pts = vec![(0.0, 0.0), (50.0, 0.0), (100.0, 0.0)];
        let (trimmed, (ux, uy)) = trim_polyline_end(&pts, 8.0);
        let tip = *trimmed.last().unwrap();
        assert!((tip.0 - 92.0).abs() < 0.01);
        assert!(tip.1.abs() < 0.01);
        assert!((ux - 1.0).abs() < 0.01);
        assert!(uy.abs() < 0.01);
    }

    #[test]
    fn test_edge_paint_priority_orders_normal_connected_selected() {
        let e_normal = DagCanvasEdge {
            from_id: "x".into(),
            to_id: "y".into(),
            from_x: 0.0,
            from_y: 0.0,
            to_x: 100.0,
            to_y: 0.0,
            implicit: false,
        };
        let e_connected = DagCanvasEdge {
            from_id: "a".into(),
            to_id: "b".into(),
            from_x: 0.0,
            from_y: 0.0,
            to_x: 100.0,
            to_y: 0.0,
            implicit: false,
        };
        let e_selected = DagCanvasEdge {
            from_id: "a".into(),
            to_id: "c".into(),
            from_x: 0.0,
            from_y: 0.0,
            to_x: 100.0,
            to_y: 0.0,
            implicit: false,
        };
        let sel_edge = ("a".to_string(), "c".to_string());
        assert_eq!(
            edge_paint_priority(&e_normal, Some(&sel_edge), Some("a")),
            EdgePaintPriority::Normal
        );
        assert_eq!(
            edge_paint_priority(&e_connected, Some(&sel_edge), Some("a")),
            EdgePaintPriority::Connected
        );
        assert_eq!(
            edge_paint_priority(&e_selected, Some(&sel_edge), Some("a")),
            EdgePaintPriority::Selected
        );
        assert!(EdgePaintPriority::Normal < EdgePaintPriority::Connected);
        assert!(EdgePaintPriority::Connected < EdgePaintPriority::Selected);
    }

    #[test]
    fn test_legacy_sequential_tasks_emit_implicit_edges_not_hit_testable() {
        let feature = make_feature(vec![
            make_task("t1", &[], None),
            make_task("t2", &[], None),
            make_task("t3", &[], None),
        ]);
        let state = DagCanvasState::from_feature(&feature);
        assert_eq!(state.edges.len(), 2);
        assert_eq!(state.edges[0].from_id, "t1");
        assert_eq!(state.edges[0].to_id, "t2");
        assert!(state.edges[0].implicit);
        assert_eq!(state.edges[1].from_id, "t2");
        assert_eq!(state.edges[1].to_id, "t3");
        assert!(state.edges[1].implicit);

        let mid_x = (state.edges[0].from_x + state.edges[0].to_x) * 0.5;
        let mid_y = state.edges[0].from_y;
        assert_eq!(state.hit_test_edge(mid_x, mid_y, 10.0), None);
        assert!(state.can_connect_wire("t1", "t2").is_ok());
    }

    #[test]
    fn test_explicit_depends_on_does_not_emit_implicit_edges() {
        let feature = make_feature(vec![
            make_task("t1", &[], None),
            make_task("t2", &[], None),
            make_task("t3", &["t1"], None),
        ]);
        let state = DagCanvasState::from_feature(&feature);
        assert_eq!(state.edges.len(), 1);
        assert_eq!(state.edges[0].from_id, "t1");
        assert_eq!(state.edges[0].to_id, "t3");
        assert!(!state.edges[0].implicit);
    }
}
