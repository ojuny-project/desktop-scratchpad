use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::f64::consts::PI;

use crate::core::geometry::{angular_distance, place_anchors_at_positions, Point, TAU};
use crate::core::ids::NodeId;
use crate::core::layout::{
    allocate_child_sectors, compute_visible_subtree_sizes, ChildSector, LayoutResult,
};
use crate::core::metrics::NodeMetrics;
use crate::core::tree::{NodeKind, WorkspaceTree};

pub const DRAG_START_THRESHOLD: f64 = 6.0;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SelectionState {
    selected: BTreeSet<NodeId>,
    focus: Option<NodeId>,
}

impl SelectionState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn selected(&self) -> &BTreeSet<NodeId> {
        &self.selected
    }

    pub fn focus(&self) -> Option<NodeId> {
        self.focus
    }

    pub fn is_empty(&self) -> bool {
        self.selected.is_empty()
    }

    pub fn len(&self) -> usize {
        self.selected.len()
    }

    pub fn is_selected(&self, node: NodeId) -> bool {
        self.selected.contains(&node)
    }

    pub fn select_only(&mut self, node: NodeId) {
        self.selected.clear();
        self.selected.insert(node);
        self.focus = Some(node);
    }

    pub fn click_node(&mut self, node: NodeId, ctrl: bool) {
        if ctrl {
            if !self.selected.remove(&node) {
                self.selected.insert(node);
            }
            self.focus = Some(node);
        } else {
            self.select_only(node);
        }
    }

    pub fn primary_click(&mut self, node: Option<NodeId>, ctrl: bool) {
        match node {
            Some(node) => self.click_node(node, ctrl),
            None => self.clear(),
        }
    }

    pub fn click_empty(&mut self) {
        self.clear();
    }

    pub fn clear(&mut self) {
        self.selected.clear();
        self.focus = None;
    }

    pub fn select_all_visible(&mut self, visible: &[NodeId]) {
        self.selected = visible.iter().copied().collect();
        let focus_kept = match self.focus {
            Some(focus) => self.selected.contains(&focus),
            None => false,
        };
        if !focus_kept {
            self.focus = visible.first().copied();
        }
    }

    pub fn set_selected(&mut self, selected: BTreeSet<NodeId>, visible: &[NodeId]) {
        self.selected = selected;
        let focus_kept = self
            .focus
            .is_some_and(|focus| self.selected.contains(&focus));
        if !focus_kept {
            self.focus = visible
                .iter()
                .copied()
                .find(|node| self.selected.contains(node));
        }
    }

    pub fn right_click(&mut self, node: Option<NodeId>) {
        if let Some(node) = node {
            if !self.selected.contains(&node) {
                self.selected.clear();
                self.selected.insert(node);
            }
            self.focus = Some(node);
        }
    }

    pub fn context_click(&mut self, node: Option<NodeId>) {
        self.right_click(node);
    }

    pub fn set_focus(&mut self, node: Option<NodeId>) {
        self.focus = node;
    }

    pub fn prepare_drag(&mut self, node: NodeId) {
        if !self.selected.contains(&node) {
            self.select_only(node);
        } else {
            self.focus = Some(node);
        }
    }

    pub fn ordered_selection(&self, visible: &[NodeId]) -> Vec<NodeId> {
        visible
            .iter()
            .copied()
            .filter(|node| self.selected.contains(node))
            .collect()
    }

    pub fn command_target(&self, tree: &WorkspaceTree) -> FocusTarget {
        focus_target(tree, self)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FocusTarget {
    Root,
    Folder(NodeId),
}

impl FocusTarget {
    pub fn folder(self) -> Option<NodeId> {
        match self {
            Self::Root => None,
            Self::Folder(folder) => Some(folder),
        }
    }
}

pub fn focus_target(tree: &WorkspaceTree, selection: &SelectionState) -> FocusTarget {
    if selection.is_empty() {
        return FocusTarget::Root;
    }
    let Some(focused) = selection.focus() else {
        return FocusTarget::Root;
    };
    let Some(node) = tree.node(focused) else {
        return FocusTarget::Root;
    };
    if node.is_folder() {
        FocusTarget::Folder(focused)
    } else {
        node.parent
            .map(FocusTarget::Folder)
            .unwrap_or(FocusTarget::Root)
    }
}

pub fn context_command_target(
    override_folder: Option<NodeId>,
    tree: &WorkspaceTree,
    selection: &SelectionState,
) -> FocusTarget {
    match override_folder {
        Some(folder) => FocusTarget::Folder(folder),
        None => focus_target(tree, selection),
    }
}

pub fn grab_offset(pointer: Point, node_center: Point) -> Point {
    Point::new(pointer.x - node_center.x, pointer.y - node_center.y)
}

pub fn center_for_pointer(pointer: Point, grab_offset: Point) -> Point {
    Point::new(pointer.x - grab_offset.x, pointer.y - grab_offset.y)
}

pub fn radial_band_offset(node_center: Point, folder_center: Point, ring_radius: f64) -> f64 {
    (node_center.distance_to(folder_center) - ring_radius).abs()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RingBandPosition {
    InsideCapture,
    DeadZone,
    OutsideEscape,
}

pub fn ring_band_position(
    node_center: Point,
    folder_center: Point,
    ring_radius: f64,
    metrics: &NodeMetrics,
) -> RingBandPosition {
    let offset = radial_band_offset(node_center, folder_center, ring_radius);
    if offset < metrics.capture_boundary() {
        RingBandPosition::InsideCapture
    } else if offset > metrics.escape_boundary() {
        RingBandPosition::OutsideEscape
    } else {
        RingBandPosition::DeadZone
    }
}

pub fn is_within_capture_boundary(
    node_center: Point,
    folder_center: Point,
    ring_radius: f64,
    metrics: &NodeMetrics,
) -> bool {
    radial_band_offset(node_center, folder_center, ring_radius) < metrics.capture_boundary()
}

pub fn is_beyond_escape_boundary(
    node_center: Point,
    folder_center: Point,
    ring_radius: f64,
    metrics: &NodeMetrics,
) -> bool {
    radial_band_offset(node_center, folder_center, ring_radius) > metrics.escape_boundary()
}

pub fn wrap_signed_angle(angle: f64) -> f64 {
    let wrapped = angle.rem_euclid(TAU);
    if wrapped > PI {
        wrapped - TAU
    } else {
        wrapped
    }
}

pub fn signed_angle_difference(from: f64, to: f64) -> f64 {
    wrap_signed_angle(to - from)
}

pub fn sector_slot_angle(sector_start: f64, sector_width: f64, count: usize, index: usize) -> f64 {
    if count == 0 {
        sector_start
    } else {
        sector_start + sector_width * (index as f64 + 0.5) / count as f64
    }
}

pub fn angular_slot_angle(reference_angle: f64, count: usize, index: usize) -> f64 {
    sector_slot_angle(reference_angle, TAU, count, index)
}

pub fn nearest_sector_slot_index(
    angle: f64,
    sector_start: f64,
    sector_width: f64,
    count: usize,
) -> usize {
    if count == 0 || sector_width <= 0.0 {
        return 0;
    }
    let relative = wrap_signed_angle(angle - sector_start);
    let fraction = if is_full_circle(sector_width) {
        (relative / sector_width).rem_euclid(1.0)
    } else {
        (relative / sector_width).clamp(0.0, 1.0)
    };
    ((fraction * count as f64).floor() as usize).min(count - 1)
}

pub fn nearest_slot_index(angle: f64, reference_angle: f64, count: usize) -> usize {
    nearest_sector_slot_index(angle, reference_angle, TAU, count)
}

fn is_full_circle(sector_width: f64) -> bool {
    (sector_width - TAU).abs() <= 1e-9
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReorderDirection {
    Previous,
    None,
    Next,
}

pub fn reorder_direction(
    angle_offset: f64,
    angular_gap: f64,
    metrics: &NodeMetrics,
) -> ReorderDirection {
    let threshold = metrics.reorder_angle_threshold(angular_gap);
    if angle_offset > threshold {
        ReorderDirection::Next
    } else if angle_offset < -threshold {
        ReorderDirection::Previous
    } else {
        ReorderDirection::None
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RingGeometry {
    pub folder: NodeId,
    pub center: Point,
    pub radius: f64,
    pub reference_angle: f64,
    pub sector_start: f64,
    pub sector_width: f64,
    pub children: Vec<NodeId>,
}

#[derive(Clone, Debug)]
pub struct DragScene {
    pub metrics: NodeMetrics,
    pub node_centers: BTreeMap<NodeId, Point>,
    pub parents: BTreeMap<NodeId, Option<NodeId>>,
    pub kinds: BTreeMap<NodeId, NodeKind>,
    pub names: BTreeMap<NodeId, String>,
    pub folder_children: BTreeMap<NodeId, Vec<NodeId>>,
    pub folder_nodes: BTreeSet<NodeId>,
    pub rings: BTreeMap<NodeId, RingGeometry>,
    pub visible_nodes: Vec<NodeId>,
    pub anchors: BTreeMap<NodeId, Point>,
    pub subtree_sizes: HashMap<NodeId, usize>,
}

impl DragScene {
    pub fn from_layout(tree: &WorkspaceTree, layout: &LayoutResult, metrics: NodeMetrics) -> Self {
        let mut subtree_sizes = HashMap::new();
        for &root in tree.top_level_nodes() {
            subtree_sizes.extend(compute_visible_subtree_sizes(tree, root));
        }
        let mut scene = Self {
            metrics,
            node_centers: BTreeMap::new(),
            parents: BTreeMap::new(),
            kinds: BTreeMap::new(),
            names: BTreeMap::new(),
            folder_children: BTreeMap::new(),
            folder_nodes: BTreeSet::new(),
            rings: BTreeMap::new(),
            visible_nodes: Vec::new(),
            anchors: tree
                .top_level_nodes()
                .iter()
                .filter_map(|&root| tree.anchor(root).map(|anchor| (root, anchor)))
                .collect(),
            subtree_sizes,
        };
        for node in tree.nodes() {
            scene.parents.insert(node.id, node.parent);
            scene.kinds.insert(node.id, node.kind);
            scene.names.insert(node.id, node.name.clone());
            if node.kind == NodeKind::Folder {
                scene.folder_nodes.insert(node.id);
                scene.folder_children.insert(node.id, node.children.clone());
            }
        }
        scene.node_centers = layout
            .targets
            .iter()
            .map(|(&node, &position)| (node, position))
            .collect();
        let visible_nodes = tree
            .visible_nodes()
            .into_iter()
            .filter(|node| scene.node_centers.contains_key(node))
            .collect();
        scene.visible_nodes = visible_nodes;
        let folders: Vec<NodeId> = scene.folder_nodes.iter().copied().collect();
        for folder in folders {
            let Some(radius) = layout.ring_radius(folder) else {
                continue;
            };
            let Some(sector_start) = layout.ring_sector_start(folder) else {
                continue;
            };
            let Some(sector_width) = layout.ring_sector_width(folder) else {
                continue;
            };
            let Some(children) = scene.folder_children.get(&folder).cloned() else {
                continue;
            };
            let mut root = folder;
            while let Some(parent) = scene.parent_of(root) {
                root = parent;
            }
            let center = scene
                .node_centers
                .get(&root)
                .copied()
                .or_else(|| layout.ring_center(folder))
                .unwrap_or(Point::ORIGIN);
            scene.rings.insert(
                folder,
                RingGeometry {
                    folder,
                    center,
                    radius,
                    reference_angle: sector_start,
                    sector_start,
                    sector_width,
                    children,
                },
            );
        }
        scene
    }

    pub fn ring(&self, folder: NodeId) -> Option<&RingGeometry> {
        self.rings.get(&folder)
    }

    pub fn node_center(&self, node: NodeId) -> Option<Point> {
        self.node_centers.get(&node).copied()
    }

    pub fn parent_of(&self, node: NodeId) -> Option<NodeId> {
        self.parents.get(&node).copied().flatten()
    }

    pub fn is_same_or_descendant_of(&self, node: NodeId, ancestor: NodeId) -> bool {
        let mut current = Some(node);
        while let Some(candidate) = current {
            if candidate == ancestor {
                return true;
            }
            current = self.parent_of(candidate);
        }
        false
    }

    pub fn validate_drop(&self, items: &[NodeId], target: &DropTarget) -> Result<(), DropRefusal> {
        let Some(folder) = target.folder() else {
            return Ok(());
        };
        for &item in items {
            if self.is_same_or_descendant_of(folder, item) {
                return Err(DropRefusal {
                    moved: item,
                    target_folder: folder,
                });
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropTarget {
    Free,
    FolderNode {
        folder: NodeId,
        insertion_index: usize,
    },
    Ring {
        folder: NodeId,
        insertion_index: usize,
    },
}

impl DropTarget {
    pub fn folder(self) -> Option<NodeId> {
        match self {
            Self::Free => None,
            Self::FolderNode { folder, .. } | Self::Ring { folder, .. } => Some(folder),
        }
    }

    pub fn insertion_index(self) -> Option<usize> {
        match self {
            Self::Free => None,
            Self::FolderNode {
                insertion_index, ..
            }
            | Self::Ring {
                insertion_index, ..
            } => Some(insertion_index),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DropRefusal {
    pub moved: NodeId,
    pub target_folder: NodeId,
}

pub fn validate_drop(
    tree: &WorkspaceTree,
    items: &[NodeId],
    target: &DropTarget,
) -> Result<(), DropRefusal> {
    let Some(folder) = target.folder() else {
        return Ok(());
    };
    for &item in items {
        if tree.is_same_or_descendant_of(folder, item) {
            return Err(DropRefusal {
                moved: item,
                target_folder: folder,
            });
        }
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq)]
pub struct DropOutcome {
    pub items: Vec<NodeId>,
    pub target: DropTarget,
    pub orders: BTreeMap<NodeId, Vec<NodeId>>,
    pub positions: BTreeMap<NodeId, Point>,
    pub anchors: BTreeMap<NodeId, Point>,
    pub needs_filesystem_move: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DragMode {
    Free,
    Captured { folder: NodeId },
}

#[derive(Clone, Debug)]
pub struct DragController {
    items: Vec<NodeId>,
    primary: NodeId,
    primary_offset: usize,
    press_pointer: Point,
    grab_offset: Point,
    origin_parents: BTreeMap<NodeId, Option<NodeId>>,
    initial_centers: BTreeMap<NodeId, Point>,
    mode: DragMode,
    target: DropTarget,
    refusal: Option<DropRefusal>,
    positions: BTreeMap<NodeId, Point>,
    orders: BTreeMap<NodeId, Vec<NodeId>>,
    last_capture_angle: Option<f64>,
    occupied_anchors: Vec<Point>,
    anchor_clearance: f64,
}

impl DragController {
    pub fn begin(
        scene: &DragScene,
        items: &[NodeId],
        primary: NodeId,
        press_pointer: Point,
    ) -> Option<Self> {
        if items.is_empty() || !items.contains(&primary) {
            return None;
        }
        if !items
            .iter()
            .all(|item| scene.node_centers.contains_key(item))
        {
            return None;
        }
        let primary_offset = items.iter().position(|&item| item == primary)?;
        let primary_center = *scene.node_centers.get(&primary)?;
        let offset = grab_offset(press_pointer, primary_center);
        let mut initial_centers = BTreeMap::new();
        let mut origin_parents = BTreeMap::new();
        for &item in items {
            initial_centers.insert(item, *scene.node_centers.get(&item)?);
            origin_parents.insert(item, scene.parent_of(item));
        }

        let mut mode = DragMode::Free;
        let mut target = DropTarget::Free;
        if let Some(parent) = scene.parent_of(primary) {
            if scene.rings.contains_key(&parent) {
                let remaining = remaining_order(scene, parent, items);
                let primary_index = scene
                    .folder_children
                    .get(&parent)
                    .and_then(|children| children.iter().position(|&child| child == primary))
                    .unwrap_or(0);
                let insertion_index = primary_index
                    .saturating_sub(primary_offset)
                    .min(remaining.len());
                mode = DragMode::Captured { folder: parent };
                target = DropTarget::Ring {
                    folder: parent,
                    insertion_index,
                };
            }
        }

        let mut controller = Self {
            items: items.to_vec(),
            primary,
            primary_offset,
            press_pointer,
            grab_offset: offset,
            origin_parents,
            initial_centers,
            mode,
            target,
            refusal: None,
            positions: BTreeMap::new(),
            orders: BTreeMap::new(),
            last_capture_angle: None,
            occupied_anchors: scene
                .anchors
                .iter()
                .filter(|entry| !items.contains(entry.0))
                .map(|entry| *entry.1)
                .collect(),
            anchor_clearance: scene.metrics.radius() * 2.0 + scene.metrics.clearance(),
        };
        controller.update(scene, press_pointer);
        Some(controller)
    }

    pub fn update(&mut self, scene: &DragScene, pointer: Point) {
        match self.mode {
            DragMode::Free => self.update_free(scene, pointer),
            DragMode::Captured { folder } => self.update_captured(scene, pointer, folder),
        }
    }

    pub fn finish(self) -> Result<DropOutcome, DropRefusal> {
        if let Some(refusal) = self.refusal {
            return Err(refusal);
        }
        let target_parent = self.target.folder();
        let needs_filesystem_move = self.items.iter().any(|item| {
            let origin = self.origin_parents.get(item).copied().flatten();
            origin != target_parent
        });
        let anchors = if self.target == DropTarget::Free {
            let desired: Vec<Point> = self
                .items
                .iter()
                .map(|item| {
                    self.positions
                        .get(item)
                        .copied()
                        .unwrap_or_else(|| self.initial_centers[item])
                })
                .collect();
            let placed =
                place_anchors_at_positions(&desired, &self.occupied_anchors, self.anchor_clearance);
            self.items.iter().copied().zip(placed).collect()
        } else {
            BTreeMap::new()
        };
        Ok(DropOutcome {
            items: self.items,
            target: self.target,
            orders: self.orders,
            positions: self.positions,
            anchors,
            needs_filesystem_move,
        })
    }

    pub fn items(&self) -> &[NodeId] {
        &self.items
    }

    pub fn primary(&self) -> NodeId {
        self.primary
    }

    pub fn primary_offset(&self) -> usize {
        self.primary_offset
    }

    pub fn mode(&self) -> DragMode {
        self.mode
    }

    pub fn is_captured(&self) -> bool {
        matches!(self.mode, DragMode::Captured { .. })
    }

    pub fn captured_folder(&self) -> Option<NodeId> {
        match self.mode {
            DragMode::Captured { folder } => Some(folder),
            DragMode::Free => None,
        }
    }

    pub fn target(&self) -> DropTarget {
        self.target
    }

    pub fn refusal(&self) -> Option<DropRefusal> {
        self.refusal
    }

    pub fn grab_offset(&self) -> Point {
        self.grab_offset
    }

    pub fn positions(&self) -> &BTreeMap<NodeId, Point> {
        &self.positions
    }

    pub fn position(&self, node: NodeId) -> Option<Point> {
        self.positions.get(&node).copied()
    }

    pub fn orders(&self) -> &BTreeMap<NodeId, Vec<NodeId>> {
        &self.orders
    }

    pub fn preview_order(&self, folder: NodeId) -> Option<&[NodeId]> {
        self.orders.get(&folder).map(Vec::as_slice)
    }

    fn child_sectors(
        &self,
        scene: &DragScene,
        ring: &RingGeometry,
        order: &[NodeId],
    ) -> Vec<ChildSector> {
        allocate_child_sectors(
            order,
            ring.sector_start,
            ring.sector_width,
            &scene.subtree_sizes,
        )
    }

    fn update_free(&mut self, scene: &DragScene, pointer: Point) {
        let delta = Point::new(
            pointer.x - self.press_pointer.x,
            pointer.y - self.press_pointer.y,
        );
        let mut free_positions = BTreeMap::new();
        for &item in &self.items {
            let initial = self.initial_centers[&item];
            free_positions.insert(item, Point::new(initial.x + delta.x, initial.y + delta.y));
        }
        let primary_initial = self.initial_centers[&self.primary];
        let candidate = Point::new(primary_initial.x + delta.x, primary_initial.y + delta.y);
        let resolution = resolve_free_target(scene, &self.items, self.primary_offset, candidate);
        self.positions = free_positions;
        self.target = resolution.target;
        self.refusal = resolution.refusal;
        if self.refusal.is_some() {
            self.mode = DragMode::Free;
            self.last_capture_angle = None;
            self.recompute_orders(scene);
            return;
        }
        match self.target {
            DropTarget::Ring { folder, .. } => {
                self.mode = DragMode::Captured { folder };
                self.last_capture_angle = scene
                    .rings
                    .get(&folder)
                    .map(|ring| angle_around(ring.center, candidate, ring.reference_angle));
                self.recompute_orders(scene);
                self.update_captured_positions(scene);
            }
            _ => {
                self.mode = DragMode::Free;
                self.last_capture_angle = None;
                self.recompute_orders(scene);
            }
        }
    }

    fn update_captured(&mut self, scene: &DragScene, pointer: Point, folder: NodeId) {
        let Some(ring) = scene.rings.get(&folder).cloned() else {
            self.mode = DragMode::Free;
            self.target = DropTarget::Free;
            self.refusal = None;
            self.last_capture_angle = None;
            self.update_free(scene, pointer);
            return;
        };
        let candidate = center_for_pointer(pointer, self.grab_offset);
        let radial_offset = radial_band_offset(candidate, ring.center, ring.radius);
        if radial_offset > scene.metrics.escape_boundary() {
            self.mode = DragMode::Free;
            self.target = DropTarget::Free;
            self.refusal = None;
            self.last_capture_angle = None;
            self.update_free(scene, pointer);
            return;
        }
        let angle = angle_around(
            ring.center,
            candidate,
            self.last_capture_angle.unwrap_or(ring.reference_angle),
        );
        let margin = sector_boundary_margin(scene, &ring);
        if !angle_within_sector_with_margin(angle, ring.sector_start, ring.sector_width, margin) {
            if let Some(next_folder) =
                find_sibling_ring_segment(scene, &self.items, &ring, candidate)
            {
                if next_folder != folder {
                    if let Some(next_ring) = scene.rings.get(&next_folder).cloned() {
                        self.mode = DragMode::Captured {
                            folder: next_folder,
                        };
                        self.last_capture_angle = Some(angle_around(
                            next_ring.center,
                            candidate,
                            next_ring.reference_angle,
                        ));
                        let insertion_index = compute_ring_insertion_index(
                            scene,
                            next_folder,
                            &self.items,
                            self.primary_offset,
                            candidate,
                        );
                        self.target = DropTarget::Ring {
                            folder: next_folder,
                            insertion_index,
                        };
                        self.refusal = first_refusal(scene, &self.items, next_folder);
                        self.recompute_orders(scene);
                        self.update_captured_positions(scene);
                        return;
                    }
                }
            }
        }
        self.last_capture_angle = Some(angle);

        let remaining = remaining_order(scene, folder, &self.items);
        let remaining_len = remaining.len();
        let total = remaining_len + self.items.len();
        let mut insertion_index = match self.target {
            DropTarget::Ring {
                folder: target_folder,
                insertion_index,
            } if target_folder == folder => insertion_index,
            _ => 0,
        };
        if insertion_index > remaining_len {
            insertion_index = remaining_len;
        }
        if total > 0 && remaining_len > 0 {
            let gap = ring.sector_width / total as f64;
            let threshold = scene.metrics.reorder_angle_threshold(gap);
            let wraps = is_full_circle(ring.sector_width);
            let max_steps = total + 1;
            for _ in 0..max_steps {
                let candidate_order = insert_block(&remaining, &self.items, insertion_index);
                let sectors = self.child_sectors(scene, &ring, &candidate_order);
                let slot_index = (insertion_index + self.primary_offset).min(total - 1);
                let Some(slot_angle) = sectors.get(slot_index).map(|sector| sector.angle) else {
                    break;
                };
                let delta = wrap_signed_angle(angle - slot_angle);
                if delta > threshold {
                    if insertion_index < remaining_len {
                        insertion_index += 1;
                    } else if wraps {
                        insertion_index = 0;
                    } else {
                        break;
                    }
                } else if delta < -threshold {
                    if insertion_index > 0 {
                        insertion_index -= 1;
                    } else if wraps {
                        insertion_index = remaining_len;
                    } else {
                        break;
                    }
                } else {
                    break;
                }
            }
        }
        self.target = DropTarget::Ring {
            folder,
            insertion_index,
        };
        self.refusal = first_refusal(scene, &self.items, folder);
        self.recompute_orders(scene);
        self.update_captured_positions(scene);
    }

    fn recompute_orders(&mut self, scene: &DragScene) {
        let mut affected = BTreeSet::new();
        for &item in &self.items {
            if let Some(parent) = self.origin_parents.get(&item).copied().flatten() {
                affected.insert(parent);
            }
        }
        let target_folder = if self.refusal.is_none() {
            self.target.folder()
        } else {
            None
        };
        if let Some(folder) = target_folder {
            affected.insert(folder);
        }
        let mut orders = BTreeMap::new();
        for folder in affected {
            let remaining = remaining_order(scene, folder, &self.items);
            let order = if self.refusal.is_none() && target_folder == Some(folder) {
                match self.target {
                    DropTarget::Ring {
                        folder: target,
                        insertion_index,
                    }
                    | DropTarget::FolderNode {
                        folder: target,
                        insertion_index,
                    } if target == folder => insert_block(&remaining, &self.items, insertion_index),
                    _ => remaining,
                }
            } else {
                remaining
            };
            orders.insert(folder, order);
        }
        self.orders = orders;
    }

    fn update_captured_positions(&mut self, scene: &DragScene) {
        let DragMode::Captured { folder } = self.mode else {
            return;
        };
        let Some(ring) = scene.rings.get(&folder).cloned() else {
            return;
        };
        let positions = {
            let Some(order) = self.orders.get(&folder) else {
                return;
            };
            if order.is_empty() {
                BTreeMap::new()
            } else {
                let sectors = self.child_sectors(scene, &ring, order);
                let mut map = BTreeMap::new();
                for &item in &self.items {
                    if let Some(index) = order.iter().position(|&candidate| candidate == item) {
                        let Some(slot) = sectors.get(index) else {
                            continue;
                        };
                        let offset = Point::from_polar(ring.radius, slot.angle);
                        map.insert(
                            item,
                            Point::new(ring.center.x + offset.x, ring.center.y + offset.y),
                        );
                    }
                }
                map
            }
        };
        self.positions = positions;
    }
}

struct FreeResolution {
    target: DropTarget,
    refusal: Option<DropRefusal>,
}

fn resolve_free_target(
    scene: &DragScene,
    items: &[NodeId],
    primary_offset: usize,
    candidate: Point,
) -> FreeResolution {
    let mut best_folder: Option<(f64, NodeId)> = None;
    for &folder in &scene.folder_nodes {
        if items
            .iter()
            .any(|&item| scene.is_same_or_descendant_of(folder, item))
        {
            continue;
        }
        let Some(&center) = scene.node_centers.get(&folder) else {
            continue;
        };
        if !scene.metrics.footprint_rect(center).contains(candidate) {
            continue;
        }
        let distance = candidate.distance_to(center);
        let replace = match best_folder {
            None => true,
            Some((best_distance, best_id)) => {
                distance < best_distance - 1e-12
                    || ((distance - best_distance).abs() <= 1e-12 && folder < best_id)
            }
        };
        if replace {
            best_folder = Some((distance, folder));
        }
    }
    if let Some((_, folder)) = best_folder {
        let insertion_index = default_insertion_index(scene, folder, items);
        let target = DropTarget::FolderNode {
            folder,
            insertion_index,
        };
        let refusal = first_refusal(scene, items, folder);
        return FreeResolution { target, refusal };
    }

    let capture_boundary = scene.metrics.capture_boundary();
    let mut best_ring: Option<(f64, f64, NodeId)> = None;
    for (&folder, ring) in &scene.rings {
        if items
            .iter()
            .any(|&item| scene.is_same_or_descendant_of(folder, item))
        {
            continue;
        }
        let angle = angle_around(ring.center, candidate, ring.reference_angle);
        if !angle_within_sector(angle, ring.sector_start, ring.sector_width) {
            continue;
        }
        let offset = radial_band_offset(candidate, ring.center, ring.radius);
        if offset < capture_boundary {
            let center_angle = ring.sector_start + ring.sector_width / 2.0;
            let angular_offset = if is_full_circle(ring.sector_width) {
                0.0
            } else {
                angular_distance(angle, center_angle)
            };
            let replace = match best_ring {
                None => true,
                Some((best_offset, best_angular, best_folder)) => {
                    offset < best_offset - 1e-12
                        || ((offset - best_offset).abs() <= 1e-12
                            && (angular_offset < best_angular - 1e-12
                                || ((angular_offset - best_angular).abs() <= 1e-12
                                    && folder < best_folder)))
                }
            };
            if replace {
                best_ring = Some((offset, angular_offset, folder));
            }
        }
    }
    if let Some((_, _, folder)) = best_ring {
        let insertion_index =
            compute_ring_insertion_index(scene, folder, items, primary_offset, candidate);
        let target = DropTarget::Ring {
            folder,
            insertion_index,
        };
        let refusal = first_refusal(scene, items, folder);
        return FreeResolution { target, refusal };
    }

    FreeResolution {
        target: DropTarget::Free,
        refusal: None,
    }
}

fn first_refusal(
    scene: &DragScene,
    items: &[NodeId],
    target_folder: NodeId,
) -> Option<DropRefusal> {
    for &item in items {
        if scene.is_same_or_descendant_of(target_folder, item) {
            return Some(DropRefusal {
                moved: item,
                target_folder,
            });
        }
    }
    None
}

fn remaining_order(scene: &DragScene, folder: NodeId, items: &[NodeId]) -> Vec<NodeId> {
    scene
        .folder_children
        .get(&folder)
        .map(|children| {
            children
                .iter()
                .copied()
                .filter(|child| !items.contains(child))
                .collect()
        })
        .unwrap_or_default()
}

fn insert_block(remaining: &[NodeId], block: &[NodeId], index: usize) -> Vec<NodeId> {
    let insertion_index = index.min(remaining.len());
    let mut order = Vec::with_capacity(remaining.len() + block.len());
    order.extend_from_slice(&remaining[..insertion_index]);
    order.extend_from_slice(block);
    order.extend_from_slice(&remaining[insertion_index..]);
    order
}

fn compute_ring_insertion_index(
    scene: &DragScene,
    folder: NodeId,
    items: &[NodeId],
    primary_offset: usize,
    candidate: Point,
) -> usize {
    let remaining = remaining_order(scene, folder, items);
    let remaining_len = remaining.len();
    let total = remaining_len + items.len();
    if total == 0 {
        return 0;
    }
    let Some(ring) = scene.rings.get(&folder) else {
        return 0;
    };
    let angle = angle_around(ring.center, candidate, ring.reference_angle);
    let mut best_index = 0usize;
    let mut best_distance = f64::INFINITY;
    for insertion_index in 0..=remaining_len {
        let candidate_order = insert_block(&remaining, items, insertion_index);
        let sectors = allocate_child_sectors(
            &candidate_order,
            ring.sector_start,
            ring.sector_width,
            &scene.subtree_sizes,
        );
        let slot_index = (insertion_index + primary_offset).min(total - 1);
        let Some(slot_angle) = sectors.get(slot_index).map(|sector| sector.angle) else {
            continue;
        };
        let distance = angular_distance(angle, slot_angle);
        if distance < best_distance - 1e-12 {
            best_distance = distance;
            best_index = insertion_index;
        }
    }
    best_index
}

fn default_insertion_index(scene: &DragScene, folder: NodeId, items: &[NodeId]) -> usize {
    let remaining = remaining_order(scene, folder, items);
    let Some(&first) = items.first() else {
        return 0;
    };
    for (index, &sibling) in remaining.iter().enumerate() {
        if compare_scene_nodes(scene, first, sibling) == Ordering::Less {
            return index;
        }
    }
    remaining.len()
}

fn compare_scene_nodes(scene: &DragScene, first: NodeId, second: NodeId) -> Ordering {
    let first_kind = scene.kinds.get(&first).copied().unwrap_or(NodeKind::File);
    let second_kind = scene.kinds.get(&second).copied().unwrap_or(NodeKind::File);
    let first_name = scene.names.get(&first).map(String::as_str).unwrap_or("");
    let second_name = scene.names.get(&second).map(String::as_str).unwrap_or("");
    first_kind
        .sort_rank()
        .cmp(&second_kind.sort_rank())
        .then_with(|| first_name.to_lowercase().cmp(&second_name.to_lowercase()))
        .then_with(|| first_name.cmp(second_name))
}

fn angle_around(center: Point, point: Point, fallback: f64) -> f64 {
    let vector = Point::new(point.x - center.x, point.y - center.y);
    if vector.length() > f64::EPSILON {
        vector.angle()
    } else {
        fallback
    }
}

fn angle_within_sector(angle: f64, sector_start: f64, sector_width: f64) -> bool {
    if is_full_circle(sector_width) {
        return true;
    }
    let relative = (angle - sector_start).rem_euclid(TAU);
    relative <= sector_width + 1e-9 || relative >= TAU - 1e-9
}

fn sector_boundary_margin(scene: &DragScene, ring: &RingGeometry) -> f64 {
    if is_full_circle(ring.sector_width) {
        return 0.0;
    }
    let angular = scene.metrics.clearance() / ring.radius.max(1.0);
    angular.min(ring.sector_width * 0.15)
}

fn angle_within_sector_with_margin(
    angle: f64,
    sector_start: f64,
    sector_width: f64,
    margin: f64,
) -> bool {
    if is_full_circle(sector_width) {
        return true;
    }
    let relative = (angle - sector_start).rem_euclid(TAU);
    relative <= sector_width + margin || relative >= TAU - margin
}

fn find_sibling_ring_segment(
    scene: &DragScene,
    items: &[NodeId],
    current: &RingGeometry,
    candidate: Point,
) -> Option<NodeId> {
    let capture_boundary = scene.metrics.capture_boundary();
    let mut best: Option<(f64, NodeId)> = None;
    for (&folder, ring) in &scene.rings {
        if folder == current.folder {
            continue;
        }
        if (ring.center.x - current.center.x).abs() > 1e-6
            || (ring.center.y - current.center.y).abs() > 1e-6
            || (ring.radius - current.radius).abs() > 1e-6
        {
            continue;
        }
        if items
            .iter()
            .any(|&item| scene.is_same_or_descendant_of(folder, item))
        {
            continue;
        }
        let angle = angle_around(ring.center, candidate, ring.reference_angle);
        if !angle_within_sector(angle, ring.sector_start, ring.sector_width) {
            continue;
        }
        if radial_band_offset(candidate, ring.center, ring.radius) >= capture_boundary {
            continue;
        }
        let center_angle = ring.sector_start + ring.sector_width / 2.0;
        let angular_offset = angular_distance(angle, center_angle);
        let replace = match best {
            None => true,
            Some((best_angular, best_folder)) => {
                angular_offset < best_angular - 1e-12
                    || ((angular_offset - best_angular).abs() <= 1e-12 && folder < best_folder)
            }
        };
        if replace {
            best = Some((angular_offset, folder));
        }
    }
    best.map(|(_, folder)| folder)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InteractionConfig {
    pub drag_start_threshold: f64,
}

impl Default for InteractionConfig {
    fn default() -> Self {
        Self {
            drag_start_threshold: DRAG_START_THRESHOLD,
        }
    }
}

#[derive(Clone, Debug)]
struct PendingPress {
    node: NodeId,
    press_pointer: Point,
    collapse_on_click: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PointerRelease {
    Click { node: Option<NodeId> },
    Dropped(DropOutcome),
    Refused(DropRefusal),
    Idle,
}

#[derive(Clone, Debug)]
pub struct InteractionController {
    selection: SelectionState,
    config: InteractionConfig,
    pending: Option<PendingPress>,
    drag: Option<DragController>,
}

impl Default for InteractionController {
    fn default() -> Self {
        Self::new()
    }
}

impl InteractionController {
    pub fn new() -> Self {
        Self {
            selection: SelectionState::new(),
            config: InteractionConfig::default(),
            pending: None,
            drag: None,
        }
    }

    pub fn with_config(config: InteractionConfig) -> Self {
        Self {
            selection: SelectionState::new(),
            config,
            pending: None,
            drag: None,
        }
    }

    pub fn selection(&self) -> &SelectionState {
        &self.selection
    }

    pub fn selection_mut(&mut self) -> &mut SelectionState {
        &mut self.selection
    }

    pub fn config(&self) -> &InteractionConfig {
        &self.config
    }

    pub fn config_mut(&mut self) -> &mut InteractionConfig {
        &mut self.config
    }

    pub fn active_drag(&self) -> Option<&DragController> {
        self.drag.as_ref()
    }

    pub fn is_dragging(&self) -> bool {
        self.drag.is_some()
    }

    pub fn pending_node(&self) -> Option<NodeId> {
        self.pending.as_ref().map(|pending| pending.node)
    }

    pub fn preview_order(&self, folder: NodeId) -> Option<&[NodeId]> {
        self.drag
            .as_ref()
            .and_then(|drag| drag.preview_order(folder))
    }

    pub fn dragged_positions(&self) -> Option<&BTreeMap<NodeId, Point>> {
        self.drag.as_ref().map(DragController::positions)
    }

    pub fn press(&mut self, scene: &DragScene, node: Option<NodeId>, pointer: Point, ctrl: bool) {
        if self.drag.is_some() {
            return;
        }
        self.pending = None;
        let Some(node) = node.filter(|node| scene.node_centers.contains_key(node)) else {
            self.selection.click_empty();
            return;
        };
        if ctrl {
            self.selection.click_node(node, true);
            self.pending = Some(PendingPress {
                node,
                press_pointer: pointer,
                collapse_on_click: false,
            });
            return;
        }
        if self.selection.is_selected(node) {
            self.selection.set_focus(Some(node));
            self.pending = Some(PendingPress {
                node,
                press_pointer: pointer,
                collapse_on_click: true,
            });
        } else {
            self.selection.select_only(node);
            self.pending = Some(PendingPress {
                node,
                press_pointer: pointer,
                collapse_on_click: false,
            });
        }
    }

    pub fn motion(&mut self, scene: &DragScene, pointer: Point) {
        if let Some(drag) = self.drag.as_mut() {
            drag.update(scene, pointer);
            return;
        }
        let Some(pending) = self.pending.clone() else {
            return;
        };
        let distance = pending.press_pointer.distance_to(pointer);
        if distance > self.config.drag_start_threshold {
            self.pending = None;
            self.begin_drag(scene, pending, pointer);
        }
    }

    pub fn release(&mut self, scene: &DragScene, pointer: Point) -> PointerRelease {
        if let Some(mut drag) = self.drag.take() {
            drag.update(scene, pointer);
            return match drag.finish() {
                Ok(outcome) => PointerRelease::Dropped(outcome),
                Err(refusal) => PointerRelease::Refused(refusal),
            };
        }
        if let Some(pending) = self.pending.take() {
            if pending.collapse_on_click {
                self.selection.select_only(pending.node);
            }
            return PointerRelease::Click {
                node: Some(pending.node),
            };
        }
        PointerRelease::Idle
    }

    pub fn cancel(&mut self) -> bool {
        let had_drag = self.drag.take().is_some();
        self.pending = None;
        had_drag
    }

    fn begin_drag(&mut self, scene: &DragScene, pending: PendingPress, pointer: Point) {
        self.selection.prepare_drag(pending.node);
        let mut items = self.selection.ordered_selection(&scene.visible_nodes);
        if !items.contains(&pending.node) {
            items.push(pending.node);
        }
        if let Some(mut drag) =
            DragController::begin(scene, &items, pending.node, pending.press_pointer)
        {
            drag.update(scene, pointer);
            self.drag = Some(drag);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::layout::layout_tree;

    fn metrics() -> NodeMetrics {
        NodeMetrics::from_footprint(40.0, 40.0)
    }

    fn scene_for(tree: &WorkspaceTree) -> DragScene {
        let metrics = metrics();
        let layout = layout_tree(tree, &metrics);
        DragScene::from_layout(tree, &layout, metrics)
    }

    fn add_folder(tree: &mut WorkspaceTree, name: &str, parent: Option<NodeId>) -> NodeId {
        tree.insert_node(NodeKind::Folder, name, parent, 0).unwrap()
    }

    fn add_file(tree: &mut WorkspaceTree, name: &str, parent: Option<NodeId>) -> NodeId {
        tree.insert_node(NodeKind::File, name, parent, 0).unwrap()
    }

    fn polar(center: Point, radius: f64, angle_degrees: f64) -> Point {
        let offset = Point::from_polar(radius, angle_degrees.to_radians());
        Point::new(center.x + offset.x, center.y + offset.y)
    }

    fn angle_from(center: Point, point: Point) -> f64 {
        Point::new(point.x - center.x, point.y - center.y).angle()
    }

    fn assert_close(actual: f64, expected: f64) {
        assert!(
            (actual - expected).abs() < 1e-7,
            "expected {expected}, got {actual}"
        );
    }

    fn ring_order(scene: &DragScene, folder: NodeId) -> Vec<NodeId> {
        scene
            .folder_children
            .get(&folder)
            .cloned()
            .unwrap_or_default()
    }

    #[test]
    fn selection_and_focus_rules_follow_click_ctrl_a_context_and_clear() {
        let mut tree = WorkspaceTree::new();
        let folder = add_folder(&mut tree, "folder", None);
        let nested = add_file(&mut tree, "hidden.txt", Some(folder));
        let top_file = add_file(&mut tree, "top.txt", None);
        let mut selection = SelectionState::new();

        selection.primary_click(Some(folder), false);
        assert!(selection.is_selected(folder));
        assert_eq!(selection.focus(), Some(folder));
        assert_eq!(focus_target(&tree, &selection), FocusTarget::Folder(folder));

        selection.primary_click(Some(top_file), false);
        assert!(!selection.is_selected(folder));
        assert!(selection.is_selected(top_file));
        assert_eq!(focus_target(&tree, &selection), FocusTarget::Root);

        selection.click_node(top_file, true);
        assert!(!selection.is_selected(top_file));
        assert_eq!(selection.focus(), Some(top_file));
        assert_eq!(focus_target(&tree, &selection), FocusTarget::Root);

        let visible = tree.visible_nodes();
        selection.select_all_visible(&visible);
        assert!(selection.is_selected(folder));
        assert!(selection.is_selected(top_file));
        assert!(!selection.is_selected(nested));
        assert!(selection.len() <= tree.visible_nodes().len());

        selection.right_click(Some(folder));
        assert!(selection.is_selected(top_file));
        assert!(selection.is_selected(folder));
        selection.right_click(Some(folder));
        assert!(selection.is_selected(top_file));
        assert!(selection.is_selected(folder));
        selection.click_empty();
        assert!(selection.is_empty());
        assert_eq!(selection.focus(), None);
        assert_eq!(focus_target(&tree, &selection), FocusTarget::Root);

        let mut selected = BTreeSet::new();
        selected.insert(top_file);
        selection.set_selected(selected, &visible);
        assert!(selection.is_selected(top_file));
        assert_eq!(selection.focus(), Some(top_file));
    }

    #[test]
    fn right_click_on_empty_canvas_preserves_node_selection() {
        let mut tree = WorkspaceTree::new();
        let first = add_file(&mut tree, "first.txt", None);
        let second = add_file(&mut tree, "second.txt", None);
        let mut selection = SelectionState::new();
        selection.select_only(first);
        selection.click_node(second, true);
        let selected = selection.selected().clone();
        let focus = selection.focus();
        selection.right_click(None);
        assert_eq!(selection.selected(), &selected);
        assert_eq!(selection.focus(), focus);
        selection.context_click(None);
        assert_eq!(selection.selected(), &selected);
        assert_eq!(selection.focus(), focus);
    }

    #[test]
    fn focus_target_chooses_focused_folder_file_parent_or_root() {
        let mut tree = WorkspaceTree::new();
        let folder = add_folder(&mut tree, "folder", None);
        let child = add_file(&mut tree, "child.txt", Some(folder));
        let top_file = add_file(&mut tree, "top.txt", None);
        let mut selection = SelectionState::new();
        assert_eq!(selection.command_target(&tree), FocusTarget::Root);
        selection.select_only(folder);
        assert_eq!(selection.command_target(&tree), FocusTarget::Folder(folder));
        selection.select_only(child);
        assert_eq!(selection.command_target(&tree), FocusTarget::Folder(folder));
        selection.select_only(top_file);
        assert_eq!(selection.command_target(&tree), FocusTarget::Root);
        assert_eq!(
            context_command_target(Some(folder), &tree, &selection),
            FocusTarget::Folder(folder)
        );
        assert_eq!(
            context_command_target(None, &tree, &selection),
            FocusTarget::Root
        );
    }

    #[test]
    fn press_and_drag_below_threshold_selects_without_starting_drag() {
        let mut tree = WorkspaceTree::new();
        let root = add_folder(&mut tree, "root", None);
        tree.set_anchor(root, Point::new(200.0, 200.0)).unwrap();
        let file = add_file(&mut tree, "file.txt", None);
        tree.set_anchor(file, Point::new(0.0, 0.0)).unwrap();
        let scene = scene_for(&tree);
        let center = scene.node_center(file).unwrap();
        let mut controller = InteractionController::new();
        controller.press(&scene, Some(file), center, false);
        controller.motion(&scene, center.offset(2.0, 0.0));
        assert!(controller.selection().is_selected(file));
        assert!(!controller.is_dragging());
        let release = controller.release(&scene, center.offset(2.0, 0.0));
        assert_eq!(release, PointerRelease::Click { node: Some(file) });
    }

    #[test]
    fn dragging_ring_child_starts_captured_and_top_level_starts_free() {
        let mut tree = WorkspaceTree::new();
        let folder = add_folder(&mut tree, "folder", None);
        tree.set_anchor(folder, Point::new(0.0, 0.0)).unwrap();
        tree.set_expanded(folder, true).unwrap();
        let child = add_file(&mut tree, "child.txt", Some(folder));
        let _sibling = add_file(&mut tree, "sibling.txt", Some(folder));
        let top = add_file(&mut tree, "top.txt", None);
        tree.set_anchor(top, Point::new(500.0, 0.0)).unwrap();
        let scene = scene_for(&tree);

        let child_center = scene.node_center(child).unwrap();
        let mut controller = InteractionController::new();
        controller.press(&scene, Some(child), child_center, false);
        controller.motion(&scene, child_center.offset(10.0, 0.0));
        assert!(matches!(
            controller.active_drag().unwrap().mode(),
            DragMode::Captured { folder: captured } if captured == folder
        ));

        let mut free_controller = InteractionController::new();
        let top_center = scene.node_center(top).unwrap();
        free_controller.press(&scene, Some(top), top_center, false);
        free_controller.motion(&scene, top_center.offset(10.0, 0.0));
        assert_eq!(
            free_controller.active_drag().unwrap().mode(),
            DragMode::Free
        );
    }

    #[test]
    fn captured_drag_stays_on_ring_radius_during_radial_pointer_motion() {
        let mut tree = WorkspaceTree::new();
        let folder = add_folder(&mut tree, "folder", None);
        tree.set_anchor(folder, Point::new(0.0, 0.0)).unwrap();
        tree.set_expanded(folder, true).unwrap();
        let first = add_file(&mut tree, "a.txt", Some(folder));
        let _second = add_file(&mut tree, "b.txt", Some(folder));
        let _third = add_file(&mut tree, "c.txt", Some(folder));
        let scene = scene_for(&tree);
        let ring = scene.ring(folder).unwrap().clone();
        let first_center = scene.node_center(first).unwrap();
        let mut controller = InteractionController::new();
        controller.press(&scene, Some(first), first_center, false);
        let inward = polar(ring.center, ring.radius - 10.0, 60.0);
        controller.motion(&scene, inward);
        let drag = controller.active_drag().unwrap();
        assert!(drag.is_captured());
        let position = drag.position(first).unwrap();
        assert!(position.distance_to(ring.center) >= ring.radius - 1e-6);
        assert!(position.distance_to(ring.center) <= ring.radius + 1e-6);

        let outward = polar(ring.center, ring.radius + 10.0, 60.0);
        controller.motion(&scene, outward);
        let drag = controller.active_drag().unwrap();
        assert!(drag.is_captured());
        let position = drag.position(first).unwrap();
        assert!(position.distance_to(ring.center) >= ring.radius - 1e-6);
        assert!(position.distance_to(ring.center) <= ring.radius + 1e-6);
    }

    #[test]
    fn angular_order_uses_midpoint_plus_margin_and_reverses_across_opposite_boundary() {
        let mut tree = WorkspaceTree::new();
        let folder = add_folder(&mut tree, "folder", None);
        tree.set_anchor(folder, Point::new(0.0, 0.0)).unwrap();
        tree.set_expanded(folder, true).unwrap();
        let a = add_file(&mut tree, "a.txt", Some(folder));
        let b = add_file(&mut tree, "b.txt", Some(folder));
        let c = add_file(&mut tree, "c.txt", Some(folder));
        let scene = scene_for(&tree);
        let ring = scene.ring(folder).unwrap().clone();
        let center = scene.node_center(a).unwrap();
        let mut controller = InteractionController::new();
        controller.press(&scene, Some(a), center, false);

        controller.motion(&scene, polar(ring.center, ring.radius, 125.0));
        assert_eq!(controller.preview_order(folder).unwrap(), &[a, b, c]);
        controller.motion(&scene, polar(ring.center, ring.radius, 132.0));
        assert_eq!(controller.preview_order(folder).unwrap(), &[b, a, c]);
        controller.motion(&scene, polar(ring.center, ring.radius, 115.0));
        assert_eq!(controller.preview_order(folder).unwrap(), &[b, a, c]);
        controller.motion(&scene, polar(ring.center, ring.radius, 105.0));
        assert_eq!(controller.preview_order(folder).unwrap(), &[a, b, c]);
    }

    #[test]
    fn capture_and_escape_boundaries_use_dead_zone_hysteresis() {
        let mut tree = WorkspaceTree::new();
        let folder = add_folder(&mut tree, "folder", None);
        tree.set_anchor(folder, Point::new(0.0, 0.0)).unwrap();
        tree.set_expanded(folder, true).unwrap();
        let _ring_child = add_file(&mut tree, "ring-child.txt", Some(folder));
        let free_file = add_file(&mut tree, "free.txt", None);
        tree.set_anchor(free_file, Point::new(400.0, 0.0)).unwrap();
        let scene = scene_for(&tree);
        let ring = scene.ring(folder).unwrap().clone();
        let node_metrics = scene.metrics;
        let capture = node_metrics.capture_boundary();
        let escape = node_metrics.escape_boundary();
        let dead_zone_radius = ring.radius + (capture + escape) / 2.0;
        let free_center = scene.node_center(free_file).unwrap();

        let mut controller = InteractionController::new();
        controller.press(&scene, Some(free_file), free_center, false);

        controller.motion(&scene, polar(ring.center, dead_zone_radius, 0.0));
        assert_eq!(controller.active_drag().unwrap().mode(), DragMode::Free);

        controller.motion(&scene, polar(ring.center, ring.radius + capture * 0.5, 0.0));
        assert!(matches!(
            controller.active_drag().unwrap().mode(),
            DragMode::Captured { folder: captured } if captured == folder
        ));

        controller.motion(&scene, polar(ring.center, dead_zone_radius, 0.0));
        assert!(matches!(
            controller.active_drag().unwrap().mode(),
            DragMode::Captured { folder: captured } if captured == folder
        ));

        controller.motion(&scene, polar(ring.center, ring.radius + escape + 1.0, 0.0));
        assert_eq!(controller.active_drag().unwrap().mode(), DragMode::Free);

        controller.motion(&scene, polar(ring.center, dead_zone_radius, 0.0));
        assert_eq!(controller.active_drag().unwrap().mode(), DragMode::Free);

        controller.motion(&scene, polar(ring.center, ring.radius + capture * 0.5, 0.0));
        assert!(matches!(
            controller.active_drag().unwrap().mode(),
            DragMode::Captured { folder: captured } if captured == folder
        ));
        assert_eq!(
            ring_band_position(
                polar(ring.center, ring.radius + capture * 0.5, 0.0),
                ring.center,
                ring.radius,
                &node_metrics
            ),
            RingBandPosition::InsideCapture
        );
        assert_eq!(
            ring_band_position(
                polar(ring.center, dead_zone_radius, 0.0),
                ring.center,
                ring.radius,
                &node_metrics
            ),
            RingBandPosition::DeadZone
        );
        assert_eq!(
            ring_band_position(
                polar(ring.center, ring.radius + escape + 1.0, 0.0),
                ring.center,
                ring.radius,
                &node_metrics
            ),
            RingBandPosition::OutsideEscape
        );
    }

    #[test]
    fn captured_release_commits_order_without_filesystem_move() {
        let mut tree = WorkspaceTree::new();
        let folder = add_folder(&mut tree, "folder", None);
        tree.set_anchor(folder, Point::new(0.0, 0.0)).unwrap();
        tree.set_expanded(folder, true).unwrap();
        let a = add_file(&mut tree, "a.txt", Some(folder));
        let b = add_file(&mut tree, "b.txt", Some(folder));
        let c = add_file(&mut tree, "c.txt", Some(folder));
        let scene = scene_for(&tree);
        let ring = scene.ring(folder).unwrap().clone();
        let center = scene.node_center(a).unwrap();
        let mut controller = InteractionController::new();
        controller.press(&scene, Some(a), center, false);
        controller.motion(&scene, polar(ring.center, ring.radius, 140.0));
        let release = controller.release(&scene, polar(ring.center, ring.radius, 140.0));
        let PointerRelease::Dropped(outcome) = release else {
            panic!("expected dropped outcome");
        };
        assert_eq!(outcome.items, vec![a]);
        assert_eq!(
            outcome.target,
            DropTarget::Ring {
                folder,
                insertion_index: 1
            }
        );
        assert_eq!(outcome.orders.get(&folder), Some(&vec![b, a, c]));
        assert!(!outcome.needs_filesystem_move);
    }

    #[test]
    fn leaving_ring_switches_to_free_and_removes_child_from_old_parent_preview() {
        let mut tree = WorkspaceTree::new();
        let folder = add_folder(&mut tree, "folder", None);
        tree.set_anchor(folder, Point::new(0.0, 0.0)).unwrap();
        tree.set_expanded(folder, true).unwrap();
        let a = add_file(&mut tree, "a.txt", Some(folder));
        let b = add_file(&mut tree, "b.txt", Some(folder));
        let c = add_file(&mut tree, "c.txt", Some(folder));
        let scene = scene_for(&tree);
        let ring = scene.ring(folder).unwrap().clone();
        let escape = scene.metrics.escape_boundary();
        let center = scene.node_center(a).unwrap();
        let mut controller = InteractionController::new();
        controller.press(&scene, Some(a), center, false);
        controller.motion(&scene, polar(ring.center, ring.radius, 140.0));
        assert_eq!(controller.preview_order(folder).unwrap(), &[b, a, c]);

        let far = polar(ring.center, ring.radius + escape + 50.0, 140.0);
        controller.motion(&scene, far);
        let drag = controller.active_drag().unwrap();
        assert_eq!(drag.mode(), DragMode::Free);
        assert_eq!(drag.preview_order(folder).unwrap(), &[b, c]);
        let release = controller.release(&scene, far);
        let PointerRelease::Dropped(outcome) = release else {
            panic!("expected dropped outcome");
        };
        assert_eq!(outcome.target, DropTarget::Free);
        assert_eq!(outcome.orders.get(&folder), Some(&vec![b, c]));
        assert!(outcome.needs_filesystem_move);
    }

    #[test]
    fn free_drag_entering_another_ring_previews_insertion_at_matching_angle() {
        let mut tree = WorkspaceTree::new();
        let source = add_folder(&mut tree, "source", None);
        tree.set_anchor(source, Point::new(0.0, 0.0)).unwrap();
        tree.set_expanded(source, true).unwrap();
        let a = add_file(&mut tree, "a.txt", Some(source));
        let b = add_file(&mut tree, "b.txt", Some(source));
        let c = add_file(&mut tree, "c.txt", Some(source));
        let target = add_folder(&mut tree, "target", None);
        tree.set_anchor(target, Point::new(600.0, 0.0)).unwrap();
        tree.set_expanded(target, true).unwrap();
        let x = add_file(&mut tree, "x.txt", Some(target));
        let y = add_file(&mut tree, "y.txt", Some(target));
        let scene = scene_for(&tree);
        let source_ring = scene.ring(source).unwrap().clone();
        let target_ring = scene.ring(target).unwrap().clone();
        let escape = scene.metrics.escape_boundary();
        let center = scene.node_center(a).unwrap();
        let mut controller = InteractionController::new();
        controller.press(&scene, Some(a), center, false);
        let far = polar(
            source_ring.center,
            source_ring.radius + escape + 50.0,
            140.0,
        );
        controller.motion(&scene, far);
        assert_eq!(controller.preview_order(source).unwrap(), &[b, c]);

        let target_point = polar(target_ring.center, target_ring.radius, 180.0);
        controller.motion(&scene, target_point);
        let drag = controller.active_drag().unwrap();
        assert_eq!(drag.mode(), DragMode::Captured { folder: target });
        assert_eq!(controller.preview_order(source).unwrap(), &[b, c]);
        assert_eq!(controller.preview_order(target).unwrap(), &[x, a, y]);

        let release = controller.release(&scene, target_point);
        let PointerRelease::Dropped(outcome) = release else {
            panic!("expected dropped outcome");
        };
        assert_eq!(
            outcome.target,
            DropTarget::Ring {
                folder: target,
                insertion_index: 1
            }
        );
        assert_eq!(outcome.orders.get(&source), Some(&vec![b, c]));
        assert_eq!(outcome.orders.get(&target), Some(&vec![x, a, y]));
        assert!(outcome.needs_filesystem_move);
    }

    #[test]
    fn free_drag_capture_respects_folder_sector_including_top_segment() {
        let mut tree = WorkspaceTree::new();
        let root = add_folder(&mut tree, "root", None);
        tree.set_anchor(root, Point::new(0.0, 0.0)).unwrap();
        tree.set_expanded(root, true).unwrap();
        let bottom = add_folder(&mut tree, "bottom", Some(root));
        let top = add_folder(&mut tree, "top", Some(root));
        tree.set_expanded(bottom, true).unwrap();
        tree.set_expanded(top, true).unwrap();
        add_file(&mut tree, "bottom.txt", Some(bottom));
        add_file(&mut tree, "top.txt", Some(top));
        let source = add_file(&mut tree, "source.txt", None);
        tree.set_anchor(source, Point::new(0.0, -900.0)).unwrap();
        let scene = scene_for(&tree);
        let top_ring = scene.ring(top).unwrap().clone();
        assert_close(top_ring.sector_start, std::f64::consts::PI);
        assert_close(top_ring.sector_width, std::f64::consts::PI);
        let source_center = scene.node_center(source).unwrap();
        let mut controller = InteractionController::new();
        controller.press(&scene, Some(source), source_center, false);
        let top_segment = polar(top_ring.center, top_ring.radius, 270.0);
        controller.motion(&scene, top_segment);
        let drag = controller.active_drag().unwrap();
        assert_eq!(drag.mode(), DragMode::Captured { folder: top });
        assert_eq!(
            drag.target(),
            DropTarget::Ring {
                folder: top,
                insertion_index: 0
            }
        );
        let outside_sector = polar(top_ring.center, top_ring.radius, 0.0);
        let mut outside_controller = InteractionController::new();
        outside_controller.press(&scene, Some(source), source_center, false);
        outside_controller.motion(&scene, outside_sector);
        let outside_drag = outside_controller.active_drag().unwrap();
        assert_ne!(outside_drag.target().folder(), Some(top));
    }

    #[test]
    fn captured_drag_crosses_between_sibling_segments_on_same_ring() {
        let mut tree = WorkspaceTree::new();
        let root = add_folder(&mut tree, "root", None);
        tree.set_anchor(root, Point::new(0.0, 0.0)).unwrap();
        tree.set_expanded(root, true).unwrap();
        let alpha = add_folder(&mut tree, "alpha", Some(root));
        let beta = add_folder(&mut tree, "beta", Some(root));
        tree.set_expanded(alpha, true).unwrap();
        tree.set_expanded(beta, true).unwrap();
        let a = add_file(&mut tree, "a.txt", Some(alpha));
        add_file(&mut tree, "b.txt", Some(beta));
        let scene = scene_for(&tree);
        let alpha_ring = scene.ring(alpha).unwrap().clone();
        let beta_ring = scene.ring(beta).unwrap().clone();
        assert_eq!(alpha_ring.center, beta_ring.center);
        assert_close(alpha_ring.radius, beta_ring.radius);
        let a_center = scene.node_center(a).unwrap();
        let beta_angle = beta_ring.sector_start + beta_ring.sector_width / 2.0;
        let target_point = polar(beta_ring.center, beta_ring.radius, beta_angle.to_degrees());
        let mut controller = InteractionController::new();
        controller.press(&scene, Some(a), a_center, false);
        controller.motion(&scene, target_point);
        let drag = controller.active_drag().unwrap();
        assert_eq!(drag.mode(), DragMode::Captured { folder: beta });
        assert_eq!(drag.target().folder(), Some(beta));
        let release = controller.release(&scene, target_point);
        let PointerRelease::Dropped(outcome) = release else {
            panic!("expected dropped outcome");
        };
        assert_eq!(outcome.target.folder(), Some(beta));
        assert_eq!(outcome.orders.get(&alpha), Some(&Vec::new()));
        assert!(outcome.orders.get(&beta).unwrap().contains(&a));
    }

    #[test]
    fn reentering_same_ring_previews_insertion_at_matching_angle() {
        let mut tree = WorkspaceTree::new();
        let folder = add_folder(&mut tree, "folder", None);
        tree.set_anchor(folder, Point::new(0.0, 0.0)).unwrap();
        tree.set_expanded(folder, true).unwrap();
        let a = add_file(&mut tree, "a.txt", Some(folder));
        let b = add_file(&mut tree, "b.txt", Some(folder));
        let c = add_file(&mut tree, "c.txt", Some(folder));
        let scene = scene_for(&tree);
        let ring = scene.ring(folder).unwrap().clone();
        let escape = scene.metrics.escape_boundary();
        let center = scene.node_center(a).unwrap();
        let mut controller = InteractionController::new();
        controller.press(&scene, Some(a), center, false);
        let far = polar(ring.center, ring.radius + escape + 50.0, 120.0);
        controller.motion(&scene, far);
        assert_eq!(controller.preview_order(folder).unwrap(), &[b, c]);
        let reentry = polar(ring.center, ring.radius, 300.0);
        controller.motion(&scene, reentry);
        assert_eq!(controller.preview_order(folder).unwrap(), &[b, c, a]);
        let drag = controller.active_drag().unwrap();
        assert_eq!(drag.mode(), DragMode::Captured { folder });
    }

    #[test]
    fn escape_cancels_drag_and_restores_predrag_preview_state() {
        let mut tree = WorkspaceTree::new();
        let folder = add_folder(&mut tree, "folder", None);
        tree.set_anchor(folder, Point::new(0.0, 0.0)).unwrap();
        tree.set_expanded(folder, true).unwrap();
        let a = add_file(&mut tree, "a.txt", Some(folder));
        let b = add_file(&mut tree, "b.txt", Some(folder));
        let c = add_file(&mut tree, "c.txt", Some(folder));
        let original_order = ring_order(&scene_for(&tree), folder);
        let scene = scene_for(&tree);
        let ring = scene.ring(folder).unwrap().clone();
        let center = scene.node_center(a).unwrap();
        let mut controller = InteractionController::new();
        controller.press(&scene, Some(a), center, false);
        controller.motion(&scene, polar(ring.center, ring.radius, 140.0));
        assert_eq!(controller.preview_order(folder).unwrap(), &[b, a, c]);
        assert!(controller.cancel());
        assert!(!controller.is_dragging());
        assert_eq!(controller.preview_order(folder), None);
        assert_eq!(ring_order(&scene, folder), original_order);
        assert_eq!(ring_order(&scene, folder), vec![a, b, c]);
        assert!(controller.selection().is_selected(a));
    }

    #[test]
    fn self_and_descendant_drops_are_refused() {
        let mut tree = WorkspaceTree::new();
        let outer = add_folder(&mut tree, "outer", None);
        tree.set_anchor(outer, Point::new(0.0, 0.0)).unwrap();
        tree.set_expanded(outer, true).unwrap();
        let inner = add_folder(&mut tree, "inner", Some(outer));
        let other = add_folder(&mut tree, "other", None);
        tree.set_anchor(other, Point::new(900.0, 0.0)).unwrap();
        let scene = scene_for(&tree);
        let outer_center = scene.node_center(outer).unwrap();
        let inner_center = scene.node_center(inner).unwrap();

        assert_eq!(
            validate_drop(
                &tree,
                &[outer],
                &DropTarget::FolderNode {
                    folder: outer,
                    insertion_index: 0
                }
            ),
            Err(DropRefusal {
                moved: outer,
                target_folder: outer
            })
        );
        assert_eq!(
            validate_drop(
                &tree,
                &[outer],
                &DropTarget::FolderNode {
                    folder: inner,
                    insertion_index: 0
                }
            ),
            Err(DropRefusal {
                moved: outer,
                target_folder: inner
            })
        );
        assert!(validate_drop(
            &tree,
            &[outer],
            &DropTarget::FolderNode {
                folder: other,
                insertion_index: 0
            }
        )
        .is_ok());

        let mut controller = InteractionController::new();
        controller.press(&scene, Some(outer), outer_center, false);
        controller.motion(&scene, inner_center);
        let drag = controller.active_drag().unwrap();
        assert_eq!(drag.mode(), DragMode::Free);
        assert_eq!(drag.refusal(), None);
        assert_eq!(drag.target(), DropTarget::Free);
        let release = controller.release(&scene, inner_center);
        let PointerRelease::Dropped(outcome) = release else {
            panic!("expected dropped outcome");
        };
        assert_eq!(outcome.target, DropTarget::Free);

        let outer_ring = scene.ring(outer).unwrap().clone();
        let mut ring_controller = InteractionController::new();
        ring_controller.press(&scene, Some(outer), outer_center, false);
        let on_own_ring = polar(outer_ring.center, outer_ring.radius, 0.0);
        ring_controller.motion(&scene, on_own_ring);
        let drag = ring_controller.active_drag().unwrap();
        assert_eq!(drag.mode(), DragMode::Free);
        assert_eq!(drag.refusal(), None);
        assert_eq!(drag.target(), DropTarget::Free);
    }

    #[test]
    fn captured_multi_item_drag_with_child_and_ancestor_refuses_drop() {
        let mut tree = WorkspaceTree::new();
        let outer = add_folder(&mut tree, "outer", None);
        tree.set_anchor(outer, Point::new(0.0, 0.0)).unwrap();
        tree.set_expanded(outer, true).unwrap();
        let child = add_file(&mut tree, "child.txt", Some(outer));
        let scene = scene_for(&tree);
        let ring = scene.ring(outer).unwrap().clone();
        let child_center = scene.node_center(child).unwrap();
        let mut controller = InteractionController::new();
        controller.selection_mut().primary_click(Some(outer), false);
        controller.selection_mut().primary_click(Some(child), true);
        controller.press(&scene, Some(child), child_center, false);
        let target_point = polar(ring.center, ring.radius, 30.0);
        controller.motion(&scene, target_point);
        let drag = controller.active_drag().unwrap();
        assert_eq!(drag.mode(), DragMode::Captured { folder: outer });
        assert_eq!(
            drag.refusal(),
            Some(DropRefusal {
                moved: outer,
                target_folder: outer
            })
        );
        assert_eq!(
            controller.release(&scene, target_point),
            PointerRelease::Refused(DropRefusal {
                moved: outer,
                target_folder: outer
            })
        );
    }

    #[test]
    fn block_drag_preserves_internal_order_and_uses_same_thresholds() {
        let mut tree = WorkspaceTree::new();
        let folder = add_folder(&mut tree, "folder", None);
        tree.set_anchor(folder, Point::new(0.0, 0.0)).unwrap();
        tree.set_expanded(folder, true).unwrap();
        let a = add_file(&mut tree, "a.txt", Some(folder));
        let b = add_file(&mut tree, "b.txt", Some(folder));
        let c = add_file(&mut tree, "c.txt", Some(folder));
        let d = add_file(&mut tree, "d.txt", Some(folder));
        let scene = scene_for(&tree);
        let ring = scene.ring(folder).unwrap().clone();
        let b_center = scene.node_center(b).unwrap();
        let mut controller = InteractionController::new();
        controller.selection_mut().primary_click(Some(b), false);
        controller.selection_mut().primary_click(Some(c), true);
        assert_eq!(
            controller
                .selection()
                .ordered_selection(&scene.visible_nodes),
            vec![b, c]
        );
        controller.press(&scene, Some(b), b_center, false);
        assert!(controller.selection().is_selected(c));

        controller.motion(&scene, polar(ring.center, ring.radius, 185.0));
        assert_eq!(controller.preview_order(folder).unwrap(), &[a, b, c, d]);
        controller.motion(&scene, polar(ring.center, ring.radius, 200.0));
        assert_eq!(controller.preview_order(folder).unwrap(), &[a, d, b, c]);
        controller.motion(&scene, polar(ring.center, ring.radius, 180.0));
        assert_eq!(controller.preview_order(folder).unwrap(), &[a, d, b, c]);
        controller.motion(&scene, polar(ring.center, ring.radius, 160.0));
        assert_eq!(controller.preview_order(folder).unwrap(), &[a, b, c, d]);
        controller.motion(&scene, polar(ring.center, ring.radius, 200.0));
        assert_eq!(controller.preview_order(folder).unwrap(), &[a, d, b, c]);

        let release = controller.release(&scene, polar(ring.center, ring.radius, 200.0));
        let PointerRelease::Dropped(outcome) = release else {
            panic!("expected dropped outcome");
        };
        assert_eq!(outcome.items, vec![b, c]);
        assert_eq!(outcome.orders.get(&folder), Some(&vec![a, d, b, c]));
        assert!(!outcome.needs_filesystem_move);
    }

    #[test]
    fn multi_item_free_drag_preserves_offsets_and_previews_folder_node_sorted_insert() {
        let mut tree = WorkspaceTree::new();
        let target = add_folder(&mut tree, "target", None);
        tree.set_anchor(target, Point::new(0.0, 0.0)).unwrap();
        let a = add_file(&mut tree, "a.txt", Some(target));
        let z = add_file(&mut tree, "z.txt", Some(target));
        let b = add_file(&mut tree, "b.txt", None);
        tree.set_anchor(b, Point::new(300.0, 0.0)).unwrap();
        let c = add_file(&mut tree, "c.txt", None);
        tree.set_anchor(c, Point::new(400.0, 0.0)).unwrap();
        let scene = scene_for(&tree);
        let b_center = scene.node_center(b).unwrap();
        let c_center = scene.node_center(c).unwrap();
        let mut controller = InteractionController::new();
        controller.selection_mut().primary_click(Some(b), false);
        controller.selection_mut().primary_click(Some(c), true);
        controller.press(&scene, Some(b), b_center, false);
        controller.motion(&scene, b_center.offset(50.0, 50.0));
        let drag = controller.active_drag().unwrap();
        assert_eq!(drag.items(), &[b, c]);
        let b_preview = drag.position(b).unwrap();
        let c_preview = drag.position(c).unwrap();
        assert!(((c_preview.x - b_preview.x) - (c_center.x - b_center.x)).abs() < 1e-9);
        assert!(((c_preview.y - b_preview.y) - (c_center.y - b_center.y)).abs() < 1e-9);

        let target_center = scene.node_center(target).unwrap();
        controller.motion(&scene, target_center);
        let drag = controller.active_drag().unwrap();
        assert_eq!(
            drag.target(),
            DropTarget::FolderNode {
                folder: target,
                insertion_index: 1
            }
        );
        assert_eq!(controller.preview_order(target).unwrap(), &[a, b, c, z]);
        let release = controller.release(&scene, target_center);
        let PointerRelease::Dropped(outcome) = release else {
            panic!("expected dropped outcome");
        };
        assert_eq!(
            outcome.target,
            DropTarget::FolderNode {
                folder: target,
                insertion_index: 1
            }
        );
        assert_eq!(outcome.orders.get(&target), Some(&vec![a, b, c, z]));
        assert!(outcome.needs_filesystem_move);
    }

    #[test]
    fn multi_item_free_drop_produces_distinct_anchors() {
        let mut tree = WorkspaceTree::new();
        let existing = add_file(&mut tree, "existing.txt", None);
        tree.set_anchor(existing, Point::new(200.0, 200.0)).unwrap();
        let first = add_file(&mut tree, "a.txt", None);
        tree.set_anchor(first, Point::new(0.0, 0.0)).unwrap();
        let second = add_file(&mut tree, "b.txt", None);
        tree.set_anchor(second, Point::new(0.0, 0.0)).unwrap();
        let scene = scene_for(&tree);
        let clearance = scene.metrics.radius() * 2.0 + scene.metrics.clearance();
        let first_center = scene.node_center(first).unwrap();
        let mut controller = InteractionController::new();
        controller.selection_mut().primary_click(Some(first), false);
        controller.selection_mut().primary_click(Some(second), true);
        controller.press(&scene, Some(first), first_center, false);
        let drop_pointer = first_center.offset(180.0, 120.0);
        controller.motion(&scene, drop_pointer);
        let release = controller.release(&scene, drop_pointer);
        let PointerRelease::Dropped(outcome) = release else {
            panic!("expected dropped outcome");
        };
        assert_eq!(outcome.target, DropTarget::Free);
        assert_eq!(outcome.anchors.len(), 2);
        let first_anchor = outcome.anchors[&first];
        let second_anchor = outcome.anchors[&second];
        assert!(first_anchor.distance_to(second_anchor) >= clearance);
        assert!(first_anchor.distance_to(Point::new(200.0, 200.0)) >= clearance);
        assert!(second_anchor.distance_to(Point::new(200.0, 200.0)) >= clearance);
    }

    #[test]
    fn nested_folder_ring_uses_structure_root_center_and_sector_slots() {
        let node_metrics = metrics();
        let mut tree = WorkspaceTree::new();
        let root = add_folder(&mut tree, "root", None);
        tree.set_anchor(root, Point::new(40.0, -10.0)).unwrap();
        tree.set_expanded(root, true).unwrap();
        let nested = add_folder(&mut tree, "nested", Some(root));
        let _sibling = add_file(&mut tree, "sibling.txt", Some(root));
        let a = add_file(&mut tree, "a.txt", Some(nested));
        let b = add_file(&mut tree, "b.txt", Some(nested));
        tree.set_expanded(nested, true).unwrap();
        let layout = layout_tree(&tree, &node_metrics);
        let scene = scene_for(&tree);
        let root_center = scene.node_center(root).unwrap();
        let nested_center = scene.node_center(nested).unwrap();
        let ring = scene.ring(nested).unwrap().clone();
        assert_eq!(ring.center, root_center);
        assert_ne!(ring.center, nested_center);
        assert_eq!(Some(ring.radius), layout.ring_radius(nested));
        assert_close(ring.reference_angle, 0.0);
        assert_close(ring.sector_start, 0.0);
        assert_close(ring.sector_width, 3.0 * std::f64::consts::PI / 2.0);
        assert_eq!(ring.children, vec![a, b]);

        let a_center = scene.node_center(a).unwrap();
        let b_center = scene.node_center(b).unwrap();
        assert_close(a_center.distance_to(root_center), ring.radius);
        assert_close(b_center.distance_to(root_center), ring.radius);
        assert!(
            crate::core::geometry::angular_distance(
                angle_from(root_center, a_center),
                3.0 * std::f64::consts::PI / 8.0
            ) < 1e-7
        );
        assert!(
            crate::core::geometry::angular_distance(
                angle_from(root_center, b_center),
                9.0 * std::f64::consts::PI / 8.0
            ) < 1e-7
        );

        let mut controller = InteractionController::new();
        controller.press(&scene, Some(a), a_center, false);
        controller.motion(&scene, polar(ring.center, ring.radius, 160.0));
        assert_eq!(controller.preview_order(nested).unwrap(), &[b, a]);
        let drag = controller.active_drag().unwrap();
        let preview = drag.position(a).unwrap();
        assert_close(preview.distance_to(root_center), ring.radius);
        assert!(
            crate::core::geometry::angular_distance(
                angle_from(root_center, preview),
                9.0 * std::f64::consts::PI / 8.0
            ) < 1e-7
        );
        controller.motion(&scene, polar(ring.center, ring.radius, 70.0));
        assert_eq!(controller.preview_order(nested).unwrap(), &[a, b]);
    }

    #[test]
    fn drag_thresholds_produce_identical_results_at_every_zoom() {
        fn run_drag(zoom: f64) -> (DragMode, Option<NodeId>, DropTarget) {
            let mut tree = WorkspaceTree::new();
            let folder = add_folder(&mut tree, "folder", None);
            tree.set_anchor(folder, Point::new(0.0, 0.0)).unwrap();
            tree.set_expanded(folder, true).unwrap();
            let _child = add_file(&mut tree, "child.txt", Some(folder));
            let free = add_file(&mut tree, "free.txt", None);
            tree.set_anchor(free, Point::new(400.0, 0.0)).unwrap();
            let scene = scene_for(&tree);
            let ring = scene.ring(folder).unwrap().clone();
            let node_metrics = scene.metrics;
            let capture = node_metrics.capture_boundary();
            let origin = Point::new(10.0, 20.0);
            let screen_to_canvas = |screen: Point| {
                Point::new((screen.x - origin.x) / zoom, (screen.y - origin.y) / zoom)
            };
            let canvas_to_screen =
                |canvas: Point| Point::new(origin.x + canvas.x * zoom, origin.y + canvas.y * zoom);
            let press_canvas = scene.node_center(free).unwrap();
            let capture_canvas = polar(ring.center, ring.radius + capture * 0.5, 0.0);
            let mut controller = InteractionController::new();
            controller.press(
                &scene,
                Some(free),
                screen_to_canvas(canvas_to_screen(press_canvas)),
                false,
            );
            controller.motion(&scene, screen_to_canvas(canvas_to_screen(capture_canvas)));
            let drag = controller.active_drag().unwrap();
            (drag.mode(), drag.captured_folder(), drag.target())
        }

        let baseline = run_drag(1.0);
        assert!(matches!(baseline.0, DragMode::Captured { .. }));
        for zoom in [0.25, 0.5, 2.0, 4.0] {
            assert_eq!(run_drag(zoom), baseline);
        }
    }
}
