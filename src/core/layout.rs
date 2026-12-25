use std::collections::HashMap;
use std::f64::consts::PI;

use crate::core::geometry::{Disc, Point, Rect, TAU};
use crate::core::ids::{NodeId, StructureId};
use crate::core::metrics::NodeMetrics;
use crate::core::tree::{NodeKind, WorkspaceTree};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LayoutResult {
    pub targets: HashMap<NodeId, Point>,
    pub ring_radii: HashMap<NodeId, f64>,
    pub ring_centers: HashMap<NodeId, Point>,
    pub ring_sector_starts: HashMap<NodeId, f64>,
    pub ring_sector_widths: HashMap<NodeId, f64>,
    pub enclosure_radii: HashMap<NodeId, f64>,
    pub structure_footprints: HashMap<StructureId, f64>,
}

impl LayoutResult {
    pub fn target(&self, node: NodeId) -> Option<Point> {
        self.targets.get(&node).copied()
    }

    pub fn position(&self, node: NodeId) -> Option<Point> {
        self.target(node)
    }

    pub fn ring_radius(&self, folder: NodeId) -> Option<f64> {
        self.ring_radii.get(&folder).copied()
    }

    pub fn ring_center(&self, folder: NodeId) -> Option<Point> {
        self.ring_centers.get(&folder).copied()
    }

    pub fn ring_sector_start(&self, folder: NodeId) -> Option<f64> {
        self.ring_sector_starts.get(&folder).copied()
    }

    pub fn ring_sector_width(&self, folder: NodeId) -> Option<f64> {
        self.ring_sector_widths.get(&folder).copied()
    }

    pub fn enclosure_radius(&self, node: NodeId) -> Option<f64> {
        self.enclosure_radii.get(&node).copied()
    }

    pub fn structure_footprint(&self, structure: StructureId) -> Option<f64> {
        self.structure_footprints.get(&structure).copied()
    }

    pub fn structure_disc(&self, structure: StructureId, center: Point) -> Option<Disc> {
        self.structure_footprint(structure)
            .map(|radius| Disc::new(center, radius))
    }

    pub fn bounding_box(&self, metrics: &NodeMetrics) -> Option<Rect> {
        Rect::union_all(
            self.targets
                .values()
                .map(|&center| metrics.footprint_rect(center)),
        )
    }
}

pub fn ring_radius_for(child_enclosures: &[f64], metrics: &NodeMetrics) -> Option<f64> {
    if child_enclosures.is_empty() {
        return None;
    }
    let radius = metrics.radius();
    let clearance = metrics.clearance();
    let mut ring_radius = 0.0_f64;
    for &enclosure in child_enclosures {
        ring_radius = ring_radius.max(radius + enclosure + clearance);
    }
    let count = child_enclosures.len();
    if count >= 2 {
        let sine = (PI / count as f64).sin();
        if sine > 0.0 {
            for (index, &enclosure) in child_enclosures.iter().enumerate() {
                let next = (index + 1) % count;
                let bound = (enclosure + child_enclosures[next] + clearance) / (2.0 * sine);
                ring_radius = ring_radius.max(bound);
            }
        }
    }
    Some(ring_radius.max(0.0))
}

pub fn child_angles(reference_angle: f64, count: usize) -> Vec<f64> {
    if count == 0 {
        return Vec::new();
    }
    let step = TAU / count as f64;
    (0..count)
        .map(|index| reference_angle + step * index as f64)
        .collect()
}

const MIN_SUBFOLDER_SECTOR_WIDTH: f64 = PI / 2.0;
const SECTOR_SLOT_ANGLE: f64 = PI / 4.0;

#[derive(Clone, Copy, Debug)]
struct Sector {
    start: f64,
    width: f64,
}

impl Sector {
    fn full_circle() -> Self {
        Self {
            start: 0.0,
            width: TAU,
        }
    }

    fn centered(start: f64, width: f64) -> Self {
        Self { start, width }
    }

    fn center_angle(self) -> f64 {
        self.start + self.width / 2.0
    }
}

#[derive(Clone, Copy, Debug)]
struct VisibleNode {
    node: NodeId,
    depth: usize,
    angle: f64,
    sector: Sector,
    has_visible_children: bool,
}

pub fn layout_tree(tree: &WorkspaceTree, metrics: &NodeMetrics) -> LayoutResult {
    let positions: HashMap<StructureId, Point> = tree
        .top_level_nodes()
        .iter()
        .map(|&root| (StructureId::from_node(root), tree.anchor_or_origin(root)))
        .collect();
    layout_tree_with_positions(tree, metrics, &positions)
}

pub fn layout_tree_with_positions(
    tree: &WorkspaceTree,
    metrics: &NodeMetrics,
    positions: &HashMap<StructureId, Point>,
) -> LayoutResult {
    let mut result = LayoutResult::default();
    for &root in tree.top_level_nodes() {
        let root_position = positions
            .get(&StructureId::from_node(root))
            .copied()
            .unwrap_or_else(|| tree.anchor_or_origin(root));
        layout_structure_into(tree, metrics, root, root_position, &mut result);
    }
    result
}

pub fn layout_structure(
    tree: &WorkspaceTree,
    metrics: &NodeMetrics,
    root: NodeId,
    root_position: Point,
) -> LayoutResult {
    let mut result = LayoutResult::default();
    layout_structure_into(tree, metrics, root, root_position, &mut result);
    result
}

fn layout_structure_into(
    tree: &WorkspaceTree,
    metrics: &NodeMetrics,
    root: NodeId,
    root_position: Point,
    result: &mut LayoutResult,
) {
    let subtree_sizes = compute_visible_subtree_sizes(tree, root);
    let mut visible_nodes = Vec::new();
    collect_visible_nodes(
        tree,
        root,
        0,
        Sector::full_circle(),
        &subtree_sizes,
        &mut visible_nodes,
    );
    if visible_nodes.is_empty() {
        return;
    }

    let max_depth = visible_nodes
        .iter()
        .map(|entry| entry.depth)
        .max()
        .unwrap_or(0);
    let ring_radii = compute_ring_radii(&visible_nodes, max_depth, metrics);

    for entry in &visible_nodes {
        let position = if entry.depth == 0 {
            root_position
        } else {
            let radius = ring_radii[entry.depth];
            let offset = Point::from_polar(radius, entry.angle);
            Point::new(root_position.x + offset.x, root_position.y + offset.y)
        };
        result.targets.insert(entry.node, position);
        if entry.has_visible_children {
            result
                .ring_radii
                .insert(entry.node, ring_radii[entry.depth + 1]);
            result.ring_centers.insert(entry.node, root_position);
            result
                .ring_sector_starts
                .insert(entry.node, entry.sector.start);
            result
                .ring_sector_widths
                .insert(entry.node, entry.sector.width);
        }
    }

    let radius = metrics.radius();
    for (index, entry) in visible_nodes.iter().enumerate() {
        let position = result.targets[&entry.node];
        let mut enclosure = radius;
        for descendant in visible_nodes.iter().skip(index + 1) {
            if descendant.depth <= entry.depth {
                break;
            }
            let distance = position.distance_to(result.targets[&descendant.node]);
            enclosure = enclosure.max(distance + radius);
        }
        result.enclosure_radii.insert(entry.node, enclosure);
    }

    let root_enclosure = visible_nodes
        .first()
        .map(|entry| result.enclosure_radii[&entry.node])
        .unwrap_or(radius);
    result
        .structure_footprints
        .insert(StructureId::from_node(root), root_enclosure);
}

pub(crate) fn compute_visible_subtree_sizes(
    tree: &WorkspaceTree,
    root: NodeId,
) -> HashMap<NodeId, usize> {
    let mut sizes = HashMap::new();
    visible_subtree_size(tree, root, &mut sizes);
    sizes
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ChildSector {
    pub angle: f64,
    pub start: f64,
    pub width: f64,
}

pub(crate) fn allocate_child_sectors(
    children: &[NodeId],
    parent_start: f64,
    parent_width: f64,
    subtree_sizes: &HashMap<NodeId, usize>,
) -> Vec<ChildSector> {
    let total_weight: usize = children
        .iter()
        .map(|child| subtree_sizes.get(child).copied().unwrap_or(1).max(1))
        .sum();
    if total_weight == 0 || children.is_empty() {
        return Vec::new();
    }
    let single_child = children.len() == 1;
    let mut cursor = parent_start;
    let mut sectors = Vec::with_capacity(children.len());
    for &child in children {
        let weight = subtree_sizes.get(&child).copied().unwrap_or(1).max(1);
        let raw_width = parent_width * weight as f64 / total_weight as f64;
        let raw_center = cursor + raw_width / 2.0;
        cursor += raw_width;
        let child_size = subtree_sizes.get(&child).copied().unwrap_or(1).max(1);
        let has_visible_children = child_size > 1;
        let width = if single_child {
            raw_width.min(sector_width_cap(child_size, has_visible_children))
        } else {
            raw_width
        };
        sectors.push(ChildSector {
            angle: raw_center,
            start: raw_center - width / 2.0,
            width,
        });
    }
    sectors
}

fn visible_subtree_size(
    tree: &WorkspaceTree,
    node_id: NodeId,
    sizes: &mut HashMap<NodeId, usize>,
) -> usize {
    if let Some(&size) = sizes.get(&node_id) {
        return size;
    }
    let Some(node) = tree.node(node_id) else {
        return 0;
    };
    let size = if node.kind == NodeKind::Folder && node.expanded && !node.children.is_empty() {
        let mut size = 1usize;
        for &child in &node.children {
            size = size.saturating_add(visible_subtree_size(tree, child, sizes));
        }
        size
    } else {
        1
    };
    sizes.insert(node_id, size);
    size
}

fn sector_width_cap(subtree_size: usize, has_visible_children: bool) -> f64 {
    if !has_visible_children {
        TAU
    } else {
        ((subtree_size.saturating_sub(1) as f64) * SECTOR_SLOT_ANGLE)
            .clamp(MIN_SUBFOLDER_SECTOR_WIDTH, TAU)
    }
}

fn collect_visible_nodes(
    tree: &WorkspaceTree,
    node_id: NodeId,
    depth: usize,
    sector: Sector,
    subtree_sizes: &HashMap<NodeId, usize>,
    visible_nodes: &mut Vec<VisibleNode>,
) {
    let Some(node) = tree.node(node_id) else {
        return;
    };
    let has_visible_children =
        node.kind == NodeKind::Folder && node.expanded && !node.children.is_empty();
    visible_nodes.push(VisibleNode {
        node: node_id,
        depth,
        angle: if depth == 0 {
            0.0
        } else {
            sector.center_angle()
        },
        sector,
        has_visible_children,
    });
    if !has_visible_children {
        return;
    }
    let child_sectors =
        allocate_child_sectors(&node.children, sector.start, sector.width, subtree_sizes);
    for (&child, child_sector) in node.children.iter().zip(child_sectors) {
        collect_visible_nodes(
            tree,
            child,
            depth + 1,
            Sector::centered(child_sector.start, child_sector.width),
            subtree_sizes,
            visible_nodes,
        );
    }
}

#[allow(clippy::needless_range_loop)]
fn compute_ring_radii(
    visible_nodes: &[VisibleNode],
    max_depth: usize,
    metrics: &NodeMetrics,
) -> Vec<f64> {
    let mut radii = vec![0.0_f64; max_depth + 1];
    let required_x = metrics.footprint_width + metrics.clearance();
    let required_y = metrics.footprint_height + metrics.clearance();
    let ring_separation = metrics.ring_min_separation().max(f64::MIN_POSITIVE);
    for depth in 1..=max_depth {
        let lower_bound = if depth == 1 {
            ring_separation * 0.5
        } else {
            radii[depth - 1] + ring_separation
        };
        let mut radius = lower_bound;
        for _ in 0..10_000 {
            let mut next = radius;
            let ring_nodes: Vec<&VisibleNode> = visible_nodes
                .iter()
                .filter(|entry| entry.depth == depth)
                .collect();
            for (first_index, first) in ring_nodes.iter().enumerate() {
                for second in ring_nodes.iter().skip(first_index + 1) {
                    let dx_factor = (first.angle.cos() - second.angle.cos()).abs();
                    let dy_factor = (first.angle.sin() - second.angle.sin()).abs();
                    if dx_factor * radius >= required_x - 1e-7
                        || dy_factor * radius >= required_y - 1e-7
                    {
                        continue;
                    }
                    let threshold_x = if dx_factor > 1e-12 {
                        required_x / dx_factor
                    } else {
                        f64::INFINITY
                    };
                    let threshold_y = if dy_factor > 1e-12 {
                        required_y / dy_factor
                    } else {
                        f64::INFINITY
                    };
                    let threshold = threshold_x.min(threshold_y);
                    if threshold.is_finite() {
                        next = next.max(threshold);
                    }
                }
                let cos_angle = first.angle.cos();
                let sin_angle = first.angle.sin();
                for previous in visible_nodes.iter().filter(|entry| entry.depth < depth) {
                    let previous_radius = radii[previous.depth];
                    let previous_x = previous_radius * previous.angle.cos();
                    let previous_y = previous_radius * previous.angle.sin();
                    let dx = (radius * cos_angle - previous_x).abs();
                    let dy = (radius * sin_angle - previous_y).abs();
                    if dx >= required_x - 1e-7 || dy >= required_y - 1e-7 {
                        continue;
                    }
                    let threshold_x = axis_next_radius(cos_angle, previous_x, required_x, radius);
                    let threshold_y = axis_next_radius(sin_angle, previous_y, required_y, radius);
                    let threshold = threshold_x.min(threshold_y);
                    if threshold.is_finite() {
                        next = next.max(threshold);
                    }
                }
            }
            if next <= radius + 1e-7 {
                break;
            }
            radius = next;
        }
        radii[depth] = radius;
    }
    radii
}

fn axis_next_radius(coefficient: f64, offset: f64, required: f64, current: f64) -> f64 {
    if coefficient.abs() <= 1e-12 {
        return f64::INFINITY;
    }
    let first_root = (offset - required) / coefficient;
    let second_root = (offset + required) / coefficient;
    let low = first_root.min(second_root);
    let high = first_root.max(second_root);
    if current <= low + 1e-9 {
        return current;
    }
    if current < high - 1e-9 {
        return high.max(current + 1e-6);
    }
    current
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::geometry::angular_distance;
    use crate::core::ids::StructureId;
    use crate::core::tree::NodeKind;

    fn metrics() -> NodeMetrics {
        NodeMetrics::from_footprint(40.0, 40.0)
    }

    fn add_folder(tree: &mut WorkspaceTree, name: &str, parent: Option<NodeId>) -> NodeId {
        tree.insert_node(NodeKind::Folder, name, parent, 0).unwrap()
    }

    fn add_file(tree: &mut WorkspaceTree, name: &str, parent: Option<NodeId>) -> NodeId {
        tree.insert_node(NodeKind::File, name, parent, 0).unwrap()
    }

    fn angle_from(center: Point, point: Point) -> f64 {
        Point::new(point.x - center.x, point.y - center.y)
            .angle()
            .rem_euclid(TAU)
    }

    fn assert_close(actual: f64, expected: f64) {
        assert!(
            (actual - expected).abs() < 1e-7,
            "expected {expected}, got {actual}"
        );
    }

    fn assert_all_nodes_clear(layout: &LayoutResult, metrics: &NodeMetrics) {
        let nodes: Vec<(NodeId, Point)> = layout
            .targets
            .iter()
            .map(|(&node, &position)| (node, position))
            .collect();
        let required_x = metrics.footprint_width + metrics.clearance();
        let required_y = metrics.footprint_height + metrics.clearance();
        for (first_index, &(first_node, first_position)) in nodes.iter().enumerate() {
            for &(second_node, second_position) in nodes.iter().skip(first_index + 1) {
                let dx = (first_position.x - second_position.x).abs();
                let dy = (first_position.y - second_position.y).abs();
                assert!(
                    dx >= required_x - 1e-7 || dy >= required_y - 1e-7,
                    "nodes {first_node} and {second_node} overlap: dx={dx}, dy={dy}"
                );
            }
        }
    }

    #[test]
    fn root_folder_places_direct_children_on_one_ring_around_root() {
        let metrics = metrics();
        let mut tree = WorkspaceTree::new();
        let root = add_folder(&mut tree, "root", None);
        tree.set_anchor(root, Point::new(10.0, -4.0)).unwrap();
        tree.set_expanded(root, true).unwrap();
        let children = [
            add_file(&mut tree, "a", Some(root)),
            add_file(&mut tree, "b", Some(root)),
            add_file(&mut tree, "c", Some(root)),
        ];
        let layout = layout_tree(&tree, &metrics);
        let center = layout.position(root).unwrap();
        assert_eq!(center, Point::new(10.0, -4.0));
        let ring_radius = layout.ring_radius(root).unwrap();
        assert_eq!(layout.ring_center(root), Some(center));
        assert_close(layout.ring_sector_start(root).unwrap(), 0.0);
        assert_close(layout.ring_sector_width(root).unwrap(), TAU);
        assert!(ring_radius > 0.0);
        for (index, &child) in children.iter().enumerate() {
            let child_center = layout.position(child).unwrap();
            assert_close(center.distance_to(child_center), ring_radius);
            let expected = TAU * (index as f64 + 0.5) / children.len() as f64;
            assert!(
                angular_distance(angle_from(center, child_center), expected) < 1e-7,
                "child {index} angle mismatch"
            );
        }
        assert_close(
            layout.enclosure_radius(root).unwrap(),
            ring_radius + metrics.radius(),
        );
        assert_eq!(
            layout.structure_footprint(StructureId::from_node(root)),
            layout.enclosure_radius(root)
        );
        assert_all_nodes_clear(&layout, &metrics);
    }

    #[test]
    fn dense_ring_grows_to_satisfy_the_angular_bound() {
        let metrics = metrics();
        let mut tree = WorkspaceTree::new();
        let root = add_folder(&mut tree, "root", None);
        tree.set_anchor(root, Point::new(0.0, 0.0)).unwrap();
        tree.set_expanded(root, true).unwrap();
        let children: Vec<NodeId> = (0..8)
            .map(|index| add_file(&mut tree, &format!("file-{index}.txt"), Some(root)))
            .collect();
        let layout = layout_tree(&tree, &metrics);
        let center = layout.position(root).unwrap();
        let radius = layout.ring_radius(root).unwrap();
        let required_x = metrics.footprint_width + metrics.clearance();
        let required_y = metrics.footprint_height + metrics.clearance();
        assert!(radius > required_x.min(required_y));
        for &child in &children {
            let child_center = layout.position(child).unwrap();
            assert_close(center.distance_to(child_center), radius);
        }
        assert_all_nodes_clear(&layout, &metrics);
    }

    #[test]
    fn nested_descendants_use_depth_rings_around_structure_root() {
        let metrics = metrics();
        let mut tree = WorkspaceTree::new();
        let root = add_folder(&mut tree, "root", None);
        tree.set_anchor(root, Point::new(5.0, 7.0)).unwrap();
        tree.set_expanded(root, true).unwrap();
        let nested = add_folder(&mut tree, "nested", Some(root));
        let sibling = add_file(&mut tree, "sibling.txt", Some(root));
        let first_leaf = add_file(&mut tree, "one.txt", Some(nested));
        let second_leaf = add_file(&mut tree, "two.txt", Some(nested));
        tree.set_expanded(nested, true).unwrap();
        let layout = layout_tree(&tree, &metrics);
        let root_center = layout.position(root).unwrap();
        let first_ring = layout.ring_radius(root).unwrap();
        let second_ring = layout.ring_radius(nested).unwrap();
        let ring_separation = metrics.ring_min_separation();
        assert!(second_ring >= first_ring + ring_separation - 1e-7);

        for node in [nested, sibling] {
            let center = layout.position(node).unwrap();
            assert_close(root_center.distance_to(center), first_ring);
        }
        let nested_center = layout.position(nested).unwrap();
        assert_eq!(layout.ring_center(nested), Some(root_center));
        assert_close(layout.ring_sector_start(nested).unwrap(), 0.0);
        assert_close(layout.ring_sector_width(nested).unwrap(), 3.0 * PI / 2.0);

        for leaf in [first_leaf, second_leaf] {
            let leaf_center = layout.position(leaf).unwrap();
            assert_close(root_center.distance_to(leaf_center), second_ring);
            assert!(nested_center.distance_to(leaf_center) < second_ring);
        }
        let sibling_center = layout.position(sibling).unwrap();
        assert!(angular_distance(angle_from(root_center, nested_center), 3.0 * PI / 4.0) < 1e-7);
        assert!(angular_distance(angle_from(root_center, sibling_center), 7.0 * PI / 4.0) < 1e-7);
        assert!(
            angular_distance(
                angle_from(root_center, layout.position(first_leaf).unwrap()),
                3.0 * PI / 8.0
            ) < 1e-7
        );
        assert!(
            angular_distance(
                angle_from(root_center, layout.position(second_leaf).unwrap()),
                9.0 * PI / 8.0
            ) < 1e-7
        );
        assert_all_nodes_clear(&layout, &metrics);
    }

    #[test]
    fn two_expanded_subfolders_place_children_on_same_outer_ring_in_separate_sectors() {
        let metrics = metrics();
        let mut tree = WorkspaceTree::new();
        let root = add_folder(&mut tree, "root", None);
        tree.set_anchor(root, Point::new(-20.0, 30.0)).unwrap();
        tree.set_expanded(root, true).unwrap();
        let first = add_folder(&mut tree, "first", Some(root));
        let second = add_folder(&mut tree, "second", Some(root));
        let first_leaf_a = add_file(&mut tree, "first-a.txt", Some(first));
        let first_leaf_b = add_file(&mut tree, "first-b.txt", Some(first));
        let second_leaf_a = add_file(&mut tree, "second-a.txt", Some(second));
        let second_leaf_b = add_file(&mut tree, "second-b.txt", Some(second));
        tree.set_expanded(first, true).unwrap();
        tree.set_expanded(second, true).unwrap();
        let layout = layout_tree(&tree, &metrics);
        let root_center = layout.position(root).unwrap();
        let outer_radius = layout.ring_radius(first).unwrap();
        assert_eq!(layout.ring_radius(second), Some(outer_radius));
        assert_eq!(layout.ring_center(first), Some(root_center));
        assert_eq!(layout.ring_center(second), Some(root_center));
        assert_close(layout.ring_sector_start(first).unwrap(), 0.0);
        assert_close(layout.ring_sector_width(first).unwrap(), PI);
        assert_close(layout.ring_sector_start(second).unwrap(), PI);
        assert_close(layout.ring_sector_width(second).unwrap(), PI);

        let first_a_center = layout.position(first_leaf_a).unwrap();
        let first_b_center = layout.position(first_leaf_b).unwrap();
        let second_a_center = layout.position(second_leaf_a).unwrap();
        let second_b_center = layout.position(second_leaf_b).unwrap();
        for center in [
            first_a_center,
            first_b_center,
            second_a_center,
            second_b_center,
        ] {
            assert_close(root_center.distance_to(center), outer_radius);
        }
        let first_a_angle = angle_from(root_center, first_a_center);
        let first_b_angle = angle_from(root_center, first_b_center);
        let second_a_angle = angle_from(root_center, second_a_center);
        let second_b_angle = angle_from(root_center, second_b_center);
        assert!(first_a_angle > 0.0 && first_a_angle < PI);
        assert!(first_b_angle > 0.0 && first_b_angle < PI);
        assert!(second_a_angle > PI && second_a_angle < TAU);
        assert!(second_b_angle > PI && second_b_angle < TAU);
        assert!(angular_distance(first_a_angle, PI / 4.0) < 1e-7);
        assert!(angular_distance(first_b_angle, 3.0 * PI / 4.0) < 1e-7);
        assert!(angular_distance(second_a_angle, 5.0 * PI / 4.0) < 1e-7);
        assert!(angular_distance(second_b_angle, 7.0 * PI / 4.0) < 1e-7);
        assert_all_nodes_clear(&layout, &metrics);
    }

    #[test]
    fn adjacent_rings_and_same_ring_nodes_never_overlap() {
        let metrics = metrics();
        let mut tree = WorkspaceTree::new();
        let root = add_folder(&mut tree, "root", None);
        tree.set_expanded(root, true).unwrap();
        let branch = add_folder(&mut tree, "branch", Some(root));
        let leaf = add_folder(&mut tree, "leaf", Some(branch));
        tree.set_expanded(branch, true).unwrap();
        tree.set_expanded(leaf, true).unwrap();
        add_file(&mut tree, "root-a.txt", Some(root));
        add_file(&mut tree, "root-b.txt", Some(root));
        add_file(&mut tree, "branch-a.txt", Some(branch));
        add_file(&mut tree, "branch-b.txt", Some(branch));
        add_file(&mut tree, "leaf-a.txt", Some(leaf));
        add_file(&mut tree, "leaf-b.txt", Some(leaf));
        let layout = layout_tree(&tree, &metrics);
        let root_ring = layout.ring_radius(root).unwrap();
        let branch_ring = layout.ring_radius(branch).unwrap();
        let leaf_ring = layout.ring_radius(leaf).unwrap();
        let ring_separation = metrics.ring_min_separation();
        assert!(branch_ring > root_ring + ring_separation - 1e-7);
        assert!(leaf_ring > branch_ring + ring_separation - 1e-7);
        assert_all_nodes_clear(&layout, &metrics);
    }

    #[test]
    fn footprint_grows_with_rings_and_collapse_hides_deeper_rings() {
        let metrics = metrics();
        let mut tree = WorkspaceTree::new();
        let root = add_folder(&mut tree, "root", None);
        tree.set_anchor(root, Point::new(0.0, 0.0)).unwrap();
        let nested = add_folder(&mut tree, "nested", Some(root));
        let hidden_leaf = add_file(&mut tree, "hidden.txt", Some(nested));
        add_file(&mut tree, "sibling.txt", Some(root));

        let root_collapsed = layout_tree(&tree, &metrics);
        assert_close(
            root_collapsed
                .structure_footprint(StructureId::from_node(root))
                .unwrap(),
            metrics.radius(),
        );
        assert_eq!(root_collapsed.targets.len(), 1);
        assert_eq!(root_collapsed.ring_radius(root), None);
        assert_eq!(root_collapsed.ring_center(root), None);
        assert_eq!(root_collapsed.ring_sector_start(root), None);
        assert_eq!(root_collapsed.ring_sector_width(root), None);
        assert_eq!(root_collapsed.position(hidden_leaf), None);

        tree.set_expanded(root, true).unwrap();
        let root_expanded = layout_tree(&tree, &metrics);
        let root_ring = root_expanded.ring_radius(root).unwrap();
        let root_footprint = root_expanded
            .structure_footprint(StructureId::from_node(root))
            .unwrap();
        assert_close(root_footprint, root_ring + metrics.radius());
        assert!(root_footprint > metrics.radius());
        assert_eq!(root_expanded.targets.len(), 3);
        assert_eq!(root_expanded.position(hidden_leaf), None);
        assert_eq!(root_expanded.ring_radius(nested), None);

        tree.set_expanded(nested, true).unwrap();
        let nested_expanded = layout_tree(&tree, &metrics);
        let expanded_footprint = nested_expanded
            .structure_footprint(StructureId::from_node(root))
            .unwrap();
        assert!(expanded_footprint > root_footprint);
        assert!(nested_expanded.position(hidden_leaf).is_some());
        assert!(nested_expanded.ring_radius(nested).is_some());
        assert!(nested_expanded.ring_center(nested).is_some());
        assert!(nested_expanded.ring_sector_start(nested).is_some());
        assert!(nested_expanded.ring_sector_width(nested).is_some());

        tree.set_expanded(nested, false).unwrap();
        let nested_collapsed = layout_tree(&tree, &metrics);
        let collapsed_footprint = nested_collapsed
            .structure_footprint(StructureId::from_node(root))
            .unwrap();
        assert!(collapsed_footprint < expanded_footprint);
        assert_close(collapsed_footprint, root_footprint);
        assert_eq!(nested_collapsed.position(hidden_leaf), None);
        assert_eq!(nested_collapsed.ring_radius(nested), None);
        assert_eq!(nested_collapsed.ring_center(nested), None);
        assert_eq!(nested_collapsed.ring_sector_start(nested), None);
        assert_eq!(nested_collapsed.ring_sector_width(nested), None);
        assert_eq!(nested_collapsed.enclosure_radius(hidden_leaf), None);

        tree.set_expanded(root, false).unwrap();
        let all_collapsed = layout_tree(&tree, &metrics);
        assert_close(
            all_collapsed
                .structure_footprint(StructureId::from_node(root))
                .unwrap(),
            metrics.radius(),
        );
        assert_close(
            all_collapsed.enclosure_radius(root).unwrap(),
            metrics.radius(),
        );
        assert_eq!(all_collapsed.targets.len(), 1);
        assert_eq!(all_collapsed.ring_radius(root), None);
        assert_eq!(all_collapsed.ring_center(root), None);
        assert_eq!(all_collapsed.ring_sector_start(root), None);
        assert_eq!(all_collapsed.ring_sector_width(root), None);
    }

    #[test]
    fn adding_and_removing_children_recalculates_ring_geometry() {
        let metrics = metrics();
        let mut tree = WorkspaceTree::new();
        let root = add_folder(&mut tree, "root", None);
        tree.set_expanded(root, true).unwrap();
        let first = add_file(&mut tree, "a.txt", Some(root));
        let second = add_file(&mut tree, "b.txt", Some(root));
        let before = layout_tree(&tree, &metrics);
        let radius_before = before.ring_radius(root).unwrap();
        let footprint_before = before
            .structure_footprint(StructureId::from_node(root))
            .unwrap();
        let angle_before = angle_from(
            before.position(root).unwrap(),
            before.position(first).unwrap(),
        );

        let mut added = Vec::new();
        for index in 0..6 {
            added.push(add_file(
                &mut tree,
                &format!("extra-{index}.txt"),
                Some(root),
            ));
        }
        let after_add = layout_tree(&tree, &metrics);
        let radius_after_add = after_add.ring_radius(root).unwrap();
        let footprint_after_add = after_add
            .structure_footprint(StructureId::from_node(root))
            .unwrap();
        assert!(radius_after_add > radius_before);
        assert!(footprint_after_add > footprint_before);
        let angle_after_add = angle_from(
            after_add.position(root).unwrap(),
            after_add.position(first).unwrap(),
        );
        assert!(angular_distance(angle_before, angle_after_add) > 1e-6);
        let children_after_add = tree.children(root).unwrap().to_vec();
        for (index, &child) in children_after_add.iter().enumerate() {
            let child_center = after_add.position(child).unwrap();
            let root_center = after_add.position(root).unwrap();
            assert_close(root_center.distance_to(child_center), radius_after_add);
            let expected = TAU * (index as f64 + 0.5) / children_after_add.len() as f64;
            assert!(angular_distance(angle_from(root_center, child_center), expected) < 1e-7);
        }

        let angle_before_remove = angle_from(
            after_add.position(root).unwrap(),
            after_add.position(second).unwrap(),
        );
        let removed = added[5];
        tree.remove_subtree(removed).unwrap();
        let after_remove = layout_tree(&tree, &metrics);
        let radius_after_remove = after_remove.ring_radius(root).unwrap();
        let footprint_after_remove = after_remove
            .structure_footprint(StructureId::from_node(root))
            .unwrap();
        assert!(radius_after_remove < radius_after_add);
        assert!(footprint_after_remove < footprint_after_add);
        assert_eq!(after_remove.position(removed), None);
        let angle_after_remove = angle_from(
            after_remove.position(root).unwrap(),
            after_remove.position(second).unwrap(),
        );
        assert!(angular_distance(angle_before_remove, angle_after_remove) > 1e-6);

        tree.remove_subtree(first).unwrap();
        tree.remove_subtree(second).unwrap();
        for extra in added.iter().take(5) {
            tree.remove_subtree(*extra).unwrap();
        }
        let empty = layout_tree(&tree, &metrics);
        assert_eq!(empty.ring_radius(root), None);
        assert_close(
            empty
                .structure_footprint(StructureId::from_node(root))
                .unwrap(),
            metrics.radius(),
        );
        assert_eq!(empty.targets.len(), 1);
    }

    #[test]
    fn same_input_produces_identical_layout_targets() {
        let metrics = metrics();
        let mut tree = WorkspaceTree::new();
        let first_root = add_folder(&mut tree, "first", None);
        let second_root = add_folder(&mut tree, "second", None);
        tree.set_anchor(first_root, Point::new(-100.0, 20.0))
            .unwrap();
        tree.set_anchor(second_root, Point::new(140.0, -30.0))
            .unwrap();
        tree.set_expanded(first_root, true).unwrap();
        tree.set_expanded(second_root, true).unwrap();
        let nested = add_folder(&mut tree, "nested", Some(first_root));
        tree.set_expanded(nested, true).unwrap();
        add_file(&mut tree, "deep.txt", Some(nested));
        add_file(&mut tree, "one.txt", Some(first_root));
        add_file(&mut tree, "two.txt", Some(second_root));
        add_file(&mut tree, "three.txt", Some(second_root));
        let first = layout_tree(&tree, &metrics);
        let second = layout_tree(&tree, &metrics);
        let third = layout_tree_with_positions(
            &tree,
            &metrics,
            &HashMap::from([
                (StructureId::from_node(first_root), Point::new(-100.0, 20.0)),
                (
                    StructureId::from_node(second_root),
                    Point::new(140.0, -30.0),
                ),
            ]),
        );
        assert_eq!(first, second);
        assert_eq!(first, third);
    }

    #[test]
    fn leaf_roots_and_empty_folders_produce_no_ring() {
        let metrics = metrics();
        let mut tree = WorkspaceTree::new();
        let file = add_file(&mut tree, "top.txt", None);
        tree.set_anchor(file, Point::new(12.0, -8.0)).unwrap();
        let empty_folder = add_folder(&mut tree, "empty", None);
        tree.set_anchor(empty_folder, Point::new(-30.0, 4.0))
            .unwrap();
        tree.set_expanded(empty_folder, true).unwrap();
        let layout = layout_tree(&tree, &metrics);
        assert_eq!(layout.position(file), Some(Point::new(12.0, -8.0)));
        assert_eq!(layout.position(empty_folder), Some(Point::new(-30.0, 4.0)));
        assert_eq!(layout.ring_radius(file), None);
        assert_eq!(layout.ring_radius(empty_folder), None);
        assert_eq!(layout.ring_center(empty_folder), None);
        assert_eq!(layout.ring_sector_start(empty_folder), None);
        assert_eq!(layout.ring_sector_width(empty_folder), None);
        assert_close(layout.enclosure_radius(file).unwrap(), metrics.radius());
        assert_close(
            layout.enclosure_radius(empty_folder).unwrap(),
            metrics.radius(),
        );
        assert_close(
            layout
                .structure_footprint(StructureId::from_node(file))
                .unwrap(),
            metrics.radius(),
        );
        let empty = layout_tree(&WorkspaceTree::new(), &metrics);
        assert!(empty.bounding_box(&metrics).is_none());
    }

    #[test]
    fn single_subfolder_ring_is_capped_to_a_quarter_turn() {
        let metrics = metrics();
        let mut tree = WorkspaceTree::new();
        let root = add_folder(&mut tree, "root", None);
        tree.set_expanded(root, true).unwrap();
        let subfolder = add_folder(&mut tree, "subfolder", Some(root));
        tree.set_expanded(subfolder, true).unwrap();
        let first = add_file(&mut tree, "first.txt", Some(subfolder));
        let second = add_file(&mut tree, "second.txt", Some(subfolder));
        let layout = layout_tree(&tree, &metrics);
        let root_center = layout.position(root).unwrap();
        let start = layout.ring_sector_start(subfolder).unwrap();
        let width = layout.ring_sector_width(subfolder).unwrap();
        assert_close(start, 3.0 * PI / 4.0);
        assert_close(width, PI / 2.0);
        for leaf in [first, second] {
            let angle = angle_from(root_center, layout.position(leaf).unwrap());
            let relative = (angle - start).rem_euclid(TAU);
            assert!(relative <= width + 1e-7);
        }
        assert_all_nodes_clear(&layout, &metrics);
    }

    #[test]
    fn heavy_subfolder_gets_a_wider_sector_than_light_siblings() {
        let metrics = metrics();
        let mut tree = WorkspaceTree::new();
        let root = add_folder(&mut tree, "root", None);
        tree.set_expanded(root, true).unwrap();
        let heavy = add_folder(&mut tree, "heavy", Some(root));
        let light = add_folder(&mut tree, "light", Some(root));
        tree.set_expanded(heavy, true).unwrap();
        tree.set_expanded(light, true).unwrap();
        for index in 0..10 {
            add_file(&mut tree, &format!("file-{index}.txt"), Some(heavy));
        }
        add_file(&mut tree, "only.txt", Some(light));
        let layout = layout_tree(&tree, &metrics);
        let heavy_width = layout.ring_sector_width(heavy).unwrap();
        let light_width = layout.ring_sector_width(light).unwrap();
        assert!(heavy_width > PI / 2.0);
        assert!(heavy_width > light_width);
        assert_all_nodes_clear(&layout, &metrics);
    }

    #[test]
    fn bounding_box_merges_visible_footprint_rectangles() {
        let metrics = metrics();
        let mut tree = WorkspaceTree::new();
        let root = add_folder(&mut tree, "root", None);
        tree.set_anchor(root, Point::new(0.0, 0.0)).unwrap();
        tree.set_expanded(root, true).unwrap();
        add_file(&mut tree, "a", Some(root));
        add_file(&mut tree, "b", Some(root));
        let layout = layout_tree(&tree, &metrics);
        let expected = Rect::union_all(
            layout
                .targets
                .values()
                .map(|&center| metrics.footprint_rect(center)),
        )
        .unwrap();
        let actual = layout.bounding_box(&metrics).unwrap();
        assert!((actual.min.x - expected.min.x).abs() < 1e-12);
        assert!((actual.min.y - expected.min.y).abs() < 1e-12);
        assert!((actual.max.x - expected.max.x).abs() < 1e-12);
        assert!((actual.max.y - expected.max.y).abs() < 1e-12);
    }
}
