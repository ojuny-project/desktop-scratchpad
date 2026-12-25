use std::collections::HashMap;

use crate::core::geometry::Point;
use crate::core::ids::StructureId;

pub const ANCHOR_ATTRACTION_FACTOR: f64 = 0.25;
pub const SOLVER_TOLERANCE: f64 = 1e-7;
pub const FINAL_SEPARATION_TOLERANCE: f64 = 1e-9;
pub const MAX_SOLVER_ITERATIONS: usize = 2048;
pub const MAX_FALLBACK_ITERATIONS: usize = 100_000;
pub const MOTION_SETTLED_EPSILON: f64 = 1e-4;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum PinState {
    #[default]
    Passive,
    Pinned(Point),
    Dragged(Point),
}

#[derive(Clone, Debug, PartialEq)]
pub struct StructureInput {
    pub id: StructureId,
    pub anchor: Point,
    pub footprint: f64,
    pub rendered: Point,
    pub pin: PinState,
}

impl StructureInput {
    pub fn passive(id: StructureId, anchor: Point, footprint: f64, rendered: Point) -> Self {
        Self {
            id,
            anchor,
            footprint,
            rendered,
            pin: PinState::Passive,
        }
    }

    pub fn pinned(
        id: StructureId,
        anchor: Point,
        footprint: f64,
        rendered: Point,
        position: Point,
    ) -> Self {
        Self {
            id,
            anchor,
            footprint,
            rendered,
            pin: PinState::Pinned(position),
        }
    }

    pub fn pinned_at_rendered(
        id: StructureId,
        anchor: Point,
        footprint: f64,
        rendered: Point,
    ) -> Self {
        Self::pinned(id, anchor, footprint, rendered, rendered)
    }

    pub fn dragged(
        id: StructureId,
        anchor: Point,
        footprint: f64,
        rendered: Point,
        position: Point,
    ) -> Self {
        Self {
            id,
            anchor,
            footprint,
            rendered,
            pin: PinState::Dragged(position),
        }
    }

    pub fn is_pinned(&self) -> bool {
        matches!(self.pin, PinState::Pinned(_) | PinState::Dragged(_))
    }

    pub fn is_dragged(&self) -> bool {
        matches!(self.pin, PinState::Dragged(_))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SolverResult {
    pub targets: HashMap<StructureId, Point>,
    pub rendered: HashMap<StructureId, Point>,
    pub anchors: HashMap<StructureId, Point>,
    pub iterations: usize,
    pub converged: bool,
    pub used_fallback: bool,
    pub max_penetration: f64,
    pub max_anchor_residual: f64,
}

impl SolverResult {
    pub fn target(&self, id: StructureId) -> Option<Point> {
        self.targets.get(&id).copied()
    }

    pub fn rendered_position(&self, id: StructureId) -> Option<Point> {
        self.rendered.get(&id).copied()
    }

    pub fn anchor(&self, id: StructureId) -> Option<Point> {
        self.anchors.get(&id).copied()
    }

    pub fn motion_settled(&self, rendered: &HashMap<StructureId, Point>) -> bool {
        motion_is_settled(rendered, &self.targets, MOTION_SETTLED_EPSILON)
    }

    pub fn motion_settled_within(
        &self,
        rendered: &HashMap<StructureId, Point>,
        epsilon: f64,
    ) -> bool {
        motion_is_settled(rendered, &self.targets, epsilon)
    }
}

pub fn max_motion_residual(
    rendered: &HashMap<StructureId, Point>,
    targets: &HashMap<StructureId, Point>,
) -> f64 {
    targets
        .iter()
        .filter_map(|(id, target)| {
            rendered
                .get(id)
                .map(|rendered_position| rendered_position.distance_to(*target))
        })
        .fold(0.0_f64, f64::max)
}

pub fn motion_is_settled(
    rendered: &HashMap<StructureId, Point>,
    targets: &HashMap<StructureId, Point>,
    epsilon: f64,
) -> bool {
    targets.iter().all(|(id, target)| {
        rendered
            .get(id)
            .map(|rendered_position| rendered_position.distance_to(*target) <= epsilon)
            .unwrap_or(false)
    })
}

pub fn motion_is_settled_default(
    rendered: &HashMap<StructureId, Point>,
    targets: &HashMap<StructureId, Point>,
) -> bool {
    motion_is_settled(rendered, targets, MOTION_SETTLED_EPSILON)
}

pub fn solve_structures(inputs: &[StructureInput]) -> SolverResult {
    let mut ordered = inputs.to_vec();
    ordered.sort_by_key(|input| input.id);
    let count = ordered.len();
    if count == 0 {
        return SolverResult {
            targets: HashMap::new(),
            rendered: HashMap::new(),
            anchors: HashMap::new(),
            iterations: 0,
            converged: true,
            used_fallback: false,
            max_penetration: 0.0,
            max_anchor_residual: 0.0,
        };
    }

    let footprints: Vec<f64> = ordered
        .iter()
        .map(|input| input.footprint.max(0.0))
        .collect();
    let anchors: Vec<Point> = ordered.iter().map(|input| input.anchor).collect();
    let initial_rendered: Vec<Point> = ordered.iter().map(|input| input.rendered).collect();
    let pinned: Vec<bool> = ordered.iter().map(StructureInput::is_pinned).collect();
    let dragged: Vec<bool> = ordered.iter().map(StructureInput::is_dragged).collect();
    let mut positions: Vec<Point> = ordered
        .iter()
        .map(|input| match input.pin {
            PinState::Pinned(position) | PinState::Dragged(position) => position,
            PinState::Passive => input.rendered,
        })
        .collect();

    let mut iterations = 0usize;
    let mut converged = false;
    let mut used_fallback = false;
    let mut last_positions = positions.clone();
    let settled_motion_threshold = SOLVER_TOLERANCE * ANCHOR_ATTRACTION_FACTOR;

    for _ in 0..MAX_SOLVER_ITERATIONS {
        iterations += 1;
        for index in 0..count {
            if !pinned[index] {
                let current = positions[index];
                let anchor = anchors[index];
                positions[index] = Point::new(
                    current.x + (anchor.x - current.x) * ANCHOR_ATTRACTION_FACTOR,
                    current.y + (anchor.y - current.y) * ANCHOR_ATTRACTION_FACTOR,
                );
            }
        }
        resolve_pairs(&mut positions, &footprints, &pinned, &dragged);
        let max_penetration = max_pair_penetration(&positions, &footprints, &dragged);
        let max_anchor_residual = maximum_anchor_residual(&positions, &anchors, &pinned);
        let max_change = maximum_position_change(&positions, &last_positions);
        if max_penetration <= SOLVER_TOLERANCE
            && (max_anchor_residual <= SOLVER_TOLERANCE || max_change <= settled_motion_threshold)
        {
            converged = true;
            break;
        }
        if max_penetration > SOLVER_TOLERANCE && max_change <= settled_motion_threshold {
            break;
        }
        last_positions = positions.clone();
    }

    let mut max_penetration = max_pair_penetration(&positions, &footprints, &dragged);
    if max_penetration > SOLVER_TOLERANCE {
        used_fallback = true;
        for _ in 0..MAX_FALLBACK_ITERATIONS {
            let moved = resolve_pairs(&mut positions, &footprints, &pinned, &dragged);
            iterations += 1;
            max_penetration = max_pair_penetration(&positions, &footprints, &dragged);
            if max_penetration <= SOLVER_TOLERANCE || !moved {
                break;
            }
        }
        converged = max_penetration <= SOLVER_TOLERANCE;
    } else if !converged {
        converged = true;
    }

    if max_penetration > FINAL_SEPARATION_TOLERANCE {
        for _ in 0..MAX_FALLBACK_ITERATIONS {
            let moved = resolve_pairs(&mut positions, &footprints, &pinned, &dragged);
            iterations += 1;
            max_penetration = max_pair_penetration(&positions, &footprints, &dragged);
            if max_penetration <= FINAL_SEPARATION_TOLERANCE || !moved {
                break;
            }
        }
    }
    if max_penetration > SOLVER_TOLERANCE {
        converged = false;
    }

    let max_anchor_residual = maximum_anchor_residual(&positions, &anchors, &pinned);
    let mut targets = HashMap::with_capacity(count);
    let mut rendered = HashMap::with_capacity(count);
    let mut anchor_map = HashMap::with_capacity(count);
    for (index, input) in ordered.iter().enumerate() {
        targets.insert(input.id, positions[index]);
        rendered.insert(input.id, initial_rendered[index]);
        anchor_map.insert(input.id, input.anchor);
    }

    SolverResult {
        targets,
        rendered,
        anchors: anchor_map,
        iterations,
        converged,
        used_fallback,
        max_penetration,
        max_anchor_residual,
    }
}

fn resolve_pairs(
    positions: &mut [Point],
    footprints: &[f64],
    pinned: &[bool],
    dragged: &[bool],
) -> bool {
    let count = positions.len();
    let mut moved = false;
    for first in 0..count {
        for second in (first + 1)..count {
            if dragged[first] || dragged[second] {
                continue;
            }
            let minimum_distance = footprints[first] + footprints[second];
            if minimum_distance <= 0.0 {
                continue;
            }
            let dx = positions[second].x - positions[first].x;
            let dy = positions[second].y - positions[first].y;
            let distance = dx.hypot(dy);
            let penetration = minimum_distance - distance;
            if penetration <= 0.0 {
                continue;
            }
            let (direction_x, direction_y) = if distance > f64::EPSILON {
                (dx / distance, dy / distance)
            } else {
                (1.0, 0.0)
            };
            match (pinned[first], pinned[second]) {
                (true, true) => {}
                (true, false) => {
                    positions[second].x += direction_x * penetration;
                    positions[second].y += direction_y * penetration;
                    moved = true;
                }
                (false, true) => {
                    positions[first].x -= direction_x * penetration;
                    positions[first].y -= direction_y * penetration;
                    moved = true;
                }
                (false, false) => {
                    let half = penetration * 0.5;
                    positions[first].x -= direction_x * half;
                    positions[first].y -= direction_y * half;
                    positions[second].x += direction_x * half;
                    positions[second].y += direction_y * half;
                    moved = true;
                }
            }
        }
    }
    moved
}

fn max_pair_penetration(positions: &[Point], footprints: &[f64], dragged: &[bool]) -> f64 {
    let mut maximum = 0.0_f64;
    for first in 0..positions.len() {
        for second in (first + 1)..positions.len() {
            if dragged[first] || dragged[second] {
                continue;
            }
            let minimum_distance = footprints[first] + footprints[second];
            if minimum_distance <= 0.0 {
                continue;
            }
            let distance = positions[first].distance_to(positions[second]);
            let penetration = (minimum_distance - distance).max(0.0);
            if penetration > maximum {
                maximum = penetration;
            }
        }
    }
    maximum
}

fn maximum_anchor_residual(positions: &[Point], anchors: &[Point], pinned: &[bool]) -> f64 {
    let mut maximum = 0.0_f64;
    for index in 0..positions.len() {
        if pinned[index] {
            continue;
        }
        let residual = positions[index].distance_to(anchors[index]);
        if residual > maximum {
            maximum = residual;
        }
    }
    maximum
}

fn maximum_position_change(current: &[Point], previous: &[Point]) -> f64 {
    let mut maximum = 0.0_f64;
    for index in 0..current.len().min(previous.len()) {
        let change = current[index].distance_to(previous[index]);
        if change > maximum {
            maximum = change;
        }
    }
    maximum
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(raw: u64) -> StructureId {
        StructureId::new(raw)
    }

    fn passive(raw: u64, anchor: Point, footprint: f64) -> StructureInput {
        StructureInput::passive(id(raw), anchor, footprint, anchor)
    }

    fn assert_no_overlap(result: &SolverResult, inputs: &[StructureInput]) {
        for (first_index, first) in inputs.iter().enumerate() {
            for second in inputs.iter().skip(first_index + 1) {
                let first_position = result.target(first.id).unwrap();
                let second_position = result.target(second.id).unwrap();
                let minimum = first.footprint.max(0.0) + second.footprint.max(0.0);
                assert!(
                    first_position.distance_to(second_position) >= minimum - 1e-6,
                    "structures {} and {} overlap",
                    first.id,
                    second.id
                );
            }
        }
    }

    #[test]
    fn disjoint_anchors_stay_at_anchors() {
        let inputs = [
            passive(1, Point::new(0.0, 0.0), 30.0),
            passive(2, Point::new(200.0, 0.0), 30.0),
        ];
        let result = solve_structures(&inputs);
        assert!(result.converged);
        assert_eq!(result.target(id(1)), Some(Point::new(0.0, 0.0)));
        assert_eq!(result.target(id(2)), Some(Point::new(200.0, 0.0)));
        assert_eq!(result.rendered_position(id(1)), Some(Point::new(0.0, 0.0)));
        assert_eq!(result.anchor(id(2)), Some(Point::new(200.0, 0.0)));
        assert_eq!(result.max_penetration, 0.0);
        assert!(result.motion_settled(&result.targets));
        assert_no_overlap(&result, &inputs);
    }

    #[test]
    fn growing_structure_pushes_whole_other_structure_without_changing_anchors() {
        let grower = StructureInput::pinned_at_rendered(
            id(1),
            Point::new(0.0, 0.0),
            60.0,
            Point::new(0.0, 0.0),
        );
        let other = passive(2, Point::new(70.0, 0.0), 20.0);
        let inputs = [grower.clone(), other.clone()];
        let result = solve_structures(&inputs);
        assert!(result.converged);
        assert_eq!(result.target(id(1)), Some(Point::new(0.0, 0.0)));
        let other_position = result.target(id(2)).unwrap();
        assert!((other_position.x - 80.0).abs() < 1e-5);
        assert!(other_position.y.abs() < 1e-5);
        assert_eq!(result.anchor(id(1)), Some(Point::new(0.0, 0.0)));
        assert_eq!(result.anchor(id(2)), Some(Point::new(70.0, 0.0)));
        assert_no_overlap(&result, &inputs);
    }

    #[test]
    fn chain_of_overlaps_settles_without_intersecting() {
        let inputs = [
            StructureInput::pinned_at_rendered(
                id(1),
                Point::new(0.0, 0.0),
                30.0,
                Point::new(0.0, 0.0),
            ),
            passive(2, Point::new(40.0, 0.0), 30.0),
            passive(3, Point::new(80.0, 0.0), 30.0),
            passive(4, Point::new(120.0, 0.0), 30.0),
        ];
        let result = solve_structures(&inputs);
        assert!(result.converged, "solver did not converge");
        assert!(result.iterations <= MAX_SOLVER_ITERATIONS + MAX_FALLBACK_ITERATIONS);
        assert_no_overlap(&result, &inputs);
        assert_eq!(result.target(id(1)), Some(Point::new(0.0, 0.0)));
    }

    #[test]
    fn shrinking_or_removing_obstruction_returns_passive_to_anchor() {
        let grower = StructureInput::pinned_at_rendered(
            id(1),
            Point::new(0.0, 0.0),
            30.0,
            Point::new(0.0, 0.0),
        );
        let other = passive(2, Point::new(50.0, 0.0), 30.0);
        let pushed = solve_structures(&[grower.clone(), other.clone()]);
        let pushed_position = pushed.target(id(2)).unwrap();
        assert!(pushed_position.x > 50.0);

        let shrunk = StructureInput::pinned_at_rendered(
            id(1),
            Point::new(0.0, 0.0),
            10.0,
            Point::new(0.0, 0.0),
        );
        let returning =
            StructureInput::passive(id(2), Point::new(50.0, 0.0), 30.0, pushed_position);
        let settled = solve_structures(&[shrunk, returning]);
        assert!(settled.converged);
        let settled_position = settled.target(id(2)).unwrap();
        assert!(settled_position.distance_to(Point::new(50.0, 0.0)) <= 1e-5);

        let dragged_away = StructureInput::pinned(
            id(1),
            Point::new(0.0, 0.0),
            30.0,
            Point::new(200.0, 0.0),
            Point::new(200.0, 0.0),
        );
        let dropped = StructureInput::passive(id(2), Point::new(50.0, 0.0), 30.0, pushed_position);
        let returned = solve_structures(&[dragged_away, dropped]);
        assert!(returned.converged);
        assert!(
            returned
                .target(id(2))
                .unwrap()
                .distance_to(Point::new(50.0, 0.0))
                <= 1e-5
        );
    }

    #[test]
    fn blocked_anchor_settles_deterministically_and_returns_when_clear() {
        let blocker = StructureInput::pinned(
            id(1),
            Point::new(0.0, 0.0),
            20.0,
            Point::new(0.0, 0.0),
            Point::new(0.0, 0.0),
        );
        let blocked = passive(2, Point::new(0.0, 0.0), 20.0);
        let first = solve_structures(&[blocker.clone(), blocked.clone()]);
        let second = solve_structures(&[blocked.clone(), blocker.clone()]);
        assert!(first.converged);
        assert_eq!(first.targets, second.targets);
        assert_eq!(first.iterations, second.iterations);
        let settled = first.target(id(2)).unwrap();
        assert!((settled.distance_to(Point::new(0.0, 0.0)) - 40.0).abs() < 1e-5);
        assert_eq!(first.target(id(1)), Some(Point::new(0.0, 0.0)));

        let clear = StructureInput::passive(id(2), Point::new(0.0, 0.0), 20.0, settled);
        let returned = solve_structures(&[clear]);
        assert!(returned.converged);
        assert!(
            returned
                .target(id(2))
                .unwrap()
                .distance_to(Point::new(0.0, 0.0))
                <= 1e-5
        );
    }

    #[test]
    fn pinned_structures_remain_at_pointer_positions() {
        let passive_structure = passive(1, Point::new(0.0, 0.0), 25.0);
        let pinned_structure = StructureInput::pinned(
            id(2),
            Point::new(90.0, 0.0),
            25.0,
            Point::new(100.0, 0.0),
            Point::new(20.0, 0.0),
        );
        let result = solve_structures(&[passive_structure.clone(), pinned_structure.clone()]);
        assert!(result.converged);
        assert_eq!(result.target(id(2)), Some(Point::new(20.0, 0.0)));
        let pushed = result.target(id(1)).unwrap();
        assert!(pushed.distance_to(Point::new(20.0, 0.0)) >= 50.0 - 1e-5);
        assert_no_overlap(&result, &[passive_structure, pinned_structure]);

        let first_pin = StructureInput::pinned(
            id(3),
            Point::new(100.0, 100.0),
            15.0,
            Point::new(100.0, 100.0),
            Point::new(100.0, 100.0),
        );
        let second_pin = StructureInput::pinned(
            id(4),
            Point::new(150.0, 120.0),
            15.0,
            Point::new(150.0, 120.0),
            Point::new(150.0, 120.0),
        );
        let overlap_pin = passive(5, Point::new(100.0, 100.0), 15.0);
        let group = solve_structures(&[first_pin, second_pin, overlap_pin]);
        assert_eq!(group.target(id(3)), Some(Point::new(100.0, 100.0)));
        assert_eq!(group.target(id(4)), Some(Point::new(150.0, 120.0)));
    }

    #[test]
    fn dragged_structures_do_not_push_passive_structures() {
        let passive_structure = passive(1, Point::new(0.0, 0.0), 25.0);
        let dragged_structure = StructureInput::dragged(
            id(2),
            Point::new(90.0, 0.0),
            25.0,
            Point::new(90.0, 0.0),
            Point::new(10.0, 0.0),
        );
        let result = solve_structures(&[passive_structure, dragged_structure]);
        assert!(result.converged);
        assert_eq!(result.target(id(1)), Some(Point::new(0.0, 0.0)));
        assert_eq!(result.target(id(2)), Some(Point::new(10.0, 0.0)));
    }

    #[test]
    fn identical_anchors_resolve_by_stable_identity_order() {
        let later = passive(7, Point::new(0.0, 0.0), 20.0);
        let earlier = passive(3, Point::new(0.0, 0.0), 20.0);
        let first = solve_structures(&[later.clone(), earlier.clone()]);
        let second = solve_structures(&[earlier, later]);
        assert_eq!(first.targets, second.targets);
        let earlier_position = first.target(id(3)).unwrap();
        let later_position = first.target(id(7)).unwrap();
        assert!(earlier_position.x < later_position.x);
        assert!((earlier_position.x + 20.0).abs() < 1e-5);
        assert!((later_position.x - 20.0).abs() < 1e-5);
    }

    #[test]
    fn fixtures_converge_deterministically_without_timing_dependence() {
        let inputs = [
            StructureInput::pinned_at_rendered(
                id(5),
                Point::new(-10.0, 15.0),
                45.0,
                Point::new(-10.0, 15.0),
            ),
            passive(2, Point::new(20.0, 10.0), 35.0),
            passive(9, Point::new(55.0, 5.0), 30.0),
            passive(1, Point::new(80.0, 30.0), 25.0),
            passive(7, Point::new(120.0, 25.0), 40.0),
        ];
        let first = solve_structures(&inputs);
        let second = solve_structures(&inputs);
        let mut reversed = inputs.to_vec();
        reversed.reverse();
        let third = solve_structures(&reversed);
        assert!(first.converged);
        assert!(first.max_penetration <= SOLVER_TOLERANCE);
        assert_eq!(first.targets, second.targets);
        assert_eq!(first.targets, third.targets);
        assert_eq!(first.iterations, second.iterations);
        assert_eq!(first.iterations, third.iterations);
        assert_no_overlap(&first, &inputs);
    }

    #[test]
    fn motion_settled_compares_rendered_positions_with_targets() {
        let mut rendered = HashMap::new();
        rendered.insert(id(1), Point::new(0.0, 0.0));
        let mut targets = HashMap::new();
        targets.insert(id(1), Point::new(0.00001, 0.0));
        assert!(motion_is_settled(
            &rendered,
            &targets,
            MOTION_SETTLED_EPSILON
        ));
        assert!(motion_is_settled_default(&rendered, &targets));
        targets.insert(id(1), Point::new(0.01, 0.0));
        assert!(!motion_is_settled(
            &rendered,
            &targets,
            MOTION_SETTLED_EPSILON
        ));
        assert!(motion_is_settled(&rendered, &targets, 0.02));
        assert!((max_motion_residual(&rendered, &targets) - 0.01).abs() < 1e-12);
    }
}
