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

    fn child(self, index: usize, count: usize) -> Self {
        let width = self.width / count as f64;
        Self {
            start: self.start + width * index as f64,
            width,
        }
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
    let mut visible_nodes = Vec::new();
    collect_visible_nodes(tree, root, 0, Sector::full_circle(), &mut visible_nodes);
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

fn collect_visible_nodes(
    tree: &WorkspaceTree,
    node_id: NodeId,
    depth: usize,
    sector: Sector,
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
        angle: sector.center_angle(),
        sector,
        has_visible_children,
    });
    if !has_visible_children {
        return;
    }
    let count = node.children.len();
    for (index, &child) in node.children.iter().enumerate() {
        collect_visible_nodes(
            tree,
            child,
            depth + 1,
            sector.child(index, count),
            visible_nodes,
        );
    }
}

fn compute_ring_radii(
    visible_nodes: &[VisibleNode],
    max_depth: usize,
    metrics: &NodeMetrics,
) -> Vec<f64> {
    let mut radii = vec![0.0_f64; max_depth + 1];
    let required_spacing = 2.0 * metrics.radius() + metrics.clearance();
    let mut previous_radius = 0.0_f64;
    for (depth, radius_slot) in radii.iter_mut().enumerate().skip(1) {
        let radial_bound = if depth == 1 {
            required_spacing
        } else {
            previous_radius + required_spacing
        };
        let mut angles: Vec<f64> = visible_nodes
            .iter()
            .filter(|entry| entry.depth == depth)
            .map(|entry| entry.angle)
            .collect();
        angles.sort_by(|first, second| first.total_cmp(second));
        let mut radius = radial_bound;
        if angles.len() >= 2 {
            for index in 0..angles.len() {
                let current = angles[index];
                let next = if index + 1 < angles.len() {
                    angles[index + 1]
                } else {
                    angles[0] + TAU
                };
                let gap = next - current;
                let sine = (gap / 2.0).sin();
                if sine > 0.0 {
                    radius = radius.max(required_spacing / (2.0 * sine));
                }
            }
        }
        *radius_slot = radius;
        previous_radius = radius;
    }
    radii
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
        let minimum = 2.0 * metrics.radius() + metrics.clearance();
        for (first_index, &(first_node, first_position)) in nodes.iter().enumerate() {
            for &(second_node, second_position) in nodes.iter().skip(first_index + 1) {
                let distance = first_position.distance_to(second_position);
                assert!(
                    distance >= minimum - 1e-7,
                    "nodes {first_node} and {second_node} are too close: {distance} < {minimum}"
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
        let radial_minimum = 2.0 * metrics.radius() + metrics.clearance();
        assert!(ring_radius >= radial_minimum - 1e-7);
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
        let required_spacing = 2.0 * metrics.radius() + metrics.clearance();
        let radial_bound = required_spacing;
        let angular_bound = required_spacing / (2.0 * (PI / children.len() as f64).sin());
        let expected = radial_bound.max(angular_bound);
        let radius = layout.ring_radius(root).unwrap();
        assert_close(radius, expected);
        assert!(radius > radial_bound);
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
        let spacing = 2.0 * metrics.radius() + metrics.clearance();
        assert!(second_ring >= first_ring + spacing - 1e-7);

        for node in [nested, sibling] {
            let center = layout.position(node).unwrap();
            assert_close(root_center.distance_to(center), first_ring);
        }
        let nested_center = layout.position(nested).unwrap();
        assert_eq!(layout.ring_center(nested), Some(root_center));
        assert_close(layout.ring_sector_start(nested).unwrap(), 0.0);
        assert_close(layout.ring_sector_width(nested).unwrap(), PI);

        for leaf in [first_leaf, second_leaf] {
            let leaf_center = layout.position(leaf).unwrap();
            assert_close(root_center.distance_to(leaf_center), second_ring);
            assert!(nested_center.distance_to(leaf_center) < second_ring);
        }
        let sibling_center = layout.position(sibling).unwrap();
        assert!(angular_distance(angle_from(root_center, nested_center), PI / 2.0) < 1e-7);
        assert!(angular_distance(angle_from(root_center, sibling_center), 3.0 * PI / 2.0) < 1e-7);
        assert!(
            angular_distance(
                angle_from(root_center, layout.position(first_leaf).unwrap()),
                PI / 4.0
            ) < 1e-7
        );
        assert!(
            angular_distance(
                angle_from(root_center, layout.position(second_leaf).unwrap()),
                3.0 * PI / 4.0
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
        let spacing = 2.0 * metrics.radius() + metrics.clearance();
        assert!(branch_ring >= root_ring + spacing - 1e-7);
        assert!(leaf_ring >= branch_ring + spacing - 1e-7);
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
