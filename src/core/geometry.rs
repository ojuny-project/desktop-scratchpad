pub const TAU: f64 = std::f64::consts::TAU;
pub const GOLDEN_ANGLE: f64 = 2.399_963_229_728_653;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

impl Point {
    pub const ORIGIN: Self = Self { x: 0.0, y: 0.0 };

    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    pub fn translated(self, delta: Point) -> Self {
        Self::new(self.x + delta.x, self.y + delta.y)
    }

    pub fn offset(self, dx: f64, dy: f64) -> Self {
        Self::new(self.x + dx, self.y + dy)
    }

    pub fn distance_to(self, other: Point) -> f64 {
        distance(self, other)
    }

    pub fn squared_distance_to(self, other: Point) -> f64 {
        let dx = other.x - self.x;
        let dy = other.y - self.y;
        dx * dx + dy * dy
    }

    pub fn direction_to(self, other: Point) -> Option<Point> {
        direction(self, other)
    }

    pub fn length(self) -> f64 {
        self.x.hypot(self.y)
    }

    pub fn normalized(self) -> Option<Point> {
        let length = self.length();
        if length <= f64::EPSILON {
            None
        } else {
            Some(Self::new(self.x / length, self.y / length))
        }
    }

    pub fn dot(self, other: Point) -> f64 {
        self.x * other.x + self.y * other.y
    }

    pub fn angle(self) -> f64 {
        self.y.atan2(self.x)
    }

    pub fn from_polar(radius: f64, angle: f64) -> Self {
        Self::new(radius * angle.cos(), radius * angle.sin())
    }
}

pub fn distance(from: Point, to: Point) -> f64 {
    (to.x - from.x).hypot(to.y - from.y)
}

pub fn direction(from: Point, to: Point) -> Option<Point> {
    Point::new(to.x - from.x, to.y - from.y).normalized()
}

pub fn normalize_angle(angle: f64) -> f64 {
    angle.rem_euclid(TAU)
}

pub fn angular_distance(first: f64, second: f64) -> f64 {
    let difference = (first - second).rem_euclid(TAU);
    difference.min(TAU - difference)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub min: Point,
    pub max: Point,
}

impl Rect {
    pub fn from_min_max(min: Point, max: Point) -> Self {
        Self {
            min: Point::new(min.x.min(max.x), min.y.min(max.y)),
            max: Point::new(min.x.max(max.x), min.y.max(max.y)),
        }
    }

    pub fn from_center_size(center: Point, width: f64, height: f64) -> Self {
        let half_width = width.max(0.0) / 2.0;
        let half_height = height.max(0.0) / 2.0;
        Self {
            min: Point::new(center.x - half_width, center.y - half_height),
            max: Point::new(center.x + half_width, center.y + half_height),
        }
    }

    pub fn from_points(points: impl IntoIterator<Item = Point>) -> Option<Self> {
        let mut iterator = points.into_iter();
        let first = iterator.next()?;
        let mut rect = Self {
            min: first,
            max: first,
        };
        for point in iterator {
            rect.min.x = rect.min.x.min(point.x);
            rect.min.y = rect.min.y.min(point.y);
            rect.max.x = rect.max.x.max(point.x);
            rect.max.y = rect.max.y.max(point.y);
        }
        Some(rect)
    }

    pub fn union(self, other: Rect) -> Rect {
        Rect {
            min: Point::new(self.min.x.min(other.min.x), self.min.y.min(other.min.y)),
            max: Point::new(self.max.x.max(other.max.x), self.max.y.max(other.max.y)),
        }
    }

    pub fn union_all(rects: impl IntoIterator<Item = Rect>) -> Option<Rect> {
        let mut iterator = rects.into_iter();
        let first = iterator.next()?;
        Some(iterator.fold(first, Rect::union))
    }

    pub fn width(&self) -> f64 {
        self.max.x - self.min.x
    }

    pub fn height(&self) -> f64 {
        self.max.y - self.min.y
    }

    pub fn center(&self) -> Point {
        Point::new(
            (self.min.x + self.max.x) / 2.0,
            (self.min.y + self.max.y) / 2.0,
        )
    }

    pub fn contains(&self, point: Point) -> bool {
        point.x >= self.min.x
            && point.x <= self.max.x
            && point.y >= self.min.y
            && point.y <= self.max.y
    }

    pub fn intersects(&self, other: Rect) -> bool {
        self.min.x <= other.max.x
            && self.max.x >= other.min.x
            && self.min.y <= other.max.y
            && self.max.y >= other.min.y
    }

    pub fn expand(&self, margin: f64) -> Rect {
        Rect {
            min: Point::new(self.min.x - margin, self.min.y - margin),
            max: Point::new(self.max.x + margin, self.max.y + margin),
        }
    }
}

pub fn bounding_box(points: impl IntoIterator<Item = Point>) -> Option<Rect> {
    Rect::from_points(points)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Disc {
    pub center: Point,
    pub radius: f64,
}

impl Disc {
    pub fn new(center: Point, radius: f64) -> Self {
        Self {
            center,
            radius: radius.max(0.0),
        }
    }

    pub fn from_footprint(center: Point, width: f64, height: f64) -> Self {
        Self {
            center,
            radius: width.max(0.0).hypot(height.max(0.0)) / 2.0,
        }
    }

    pub fn center_distance(&self, other: Disc) -> f64 {
        self.center.distance_to(other.center)
    }

    pub fn penetration(&self, other: Disc) -> f64 {
        (self.radius + other.radius - self.center_distance(other)).max(0.0)
    }

    pub fn overlaps(&self, other: Disc) -> bool {
        self.penetration(other) > 0.0
    }

    pub fn contains_point(&self, point: Point) -> bool {
        self.center.distance_to(point) <= self.radius
    }

    pub fn bounding_box(&self) -> Rect {
        Rect::from_center_size(self.center, self.radius * 2.0, self.radius * 2.0)
    }
}

pub fn place_anchor(desired: Point, occupied: &[Point], clearance: f64) -> Point {
    let clearance = clearance.max(1.0);
    let is_clear = |candidate: Point| {
        occupied
            .iter()
            .all(|existing| candidate.distance_to(*existing) >= clearance)
    };
    if is_clear(desired) {
        return desired;
    }
    for step in 1..=20_000usize {
        let radius = clearance * (0.55 + (step as f64).sqrt() * 0.35);
        let angle = step as f64 * GOLDEN_ANGLE;
        let candidate = desired.translated(Point::from_polar(radius, angle));
        if is_clear(candidate) {
            return candidate;
        }
    }
    desired.offset(clearance * 20_000.0, 0.0)
}

pub fn place_anchors(
    desired: Point,
    occupied: &[Point],
    clearance: f64,
    count: usize,
) -> Vec<Point> {
    let mut taken = occupied.to_vec();
    let mut placed = Vec::with_capacity(count);
    for _ in 0..count {
        let anchor = place_anchor(desired, &taken, clearance);
        taken.push(anchor);
        placed.push(anchor);
    }
    placed
}

pub fn place_anchors_at_positions(
    positions: &[Point],
    occupied: &[Point],
    clearance: f64,
) -> Vec<Point> {
    let mut taken = occupied.to_vec();
    let mut placed = Vec::with_capacity(positions.len());
    for &desired in positions {
        let anchor = place_anchor(desired, &taken, clearance);
        taken.push(anchor);
        placed.push(anchor);
    }
    placed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn point_distance_and_direction_helpers() {
        let origin = Point::new(0.0, 0.0);
        let target = Point::new(3.0, 4.0);
        assert_eq!(distance(origin, target), 5.0);
        let dir = direction(origin, target).unwrap();
        assert!((dir.x - 0.6).abs() < 1e-12);
        assert!((dir.y - 0.8).abs() < 1e-12);
        assert!(direction(origin, origin).is_none());
    }

    #[test]
    fn footprint_disc_and_rect_helpers_match_formulas() {
        let disc = Disc::from_footprint(Point::new(10.0, 20.0), 30.0, 40.0);
        assert!((disc.radius - 25.0).abs() < 1e-12);
        let rect = Rect::from_center_size(Point::new(10.0, 20.0), 30.0, 40.0);
        assert_eq!(rect.center(), Point::new(10.0, 20.0));
        assert_eq!(rect.width(), 30.0);
        assert_eq!(rect.height(), 40.0);
        assert!(rect.contains(Point::new(10.0, 20.0)));
        assert!(rect.intersects(Rect::from_center_size(Point::new(25.0, 20.0), 10.0, 10.0)));
        assert!(!rect.intersects(Rect::from_center_size(Point::new(60.0, 20.0), 10.0, 10.0)));
    }

    #[test]
    fn bounding_box_unions_points_and_rects() {
        let box_from_points = bounding_box([
            Point::new(-2.0, 5.0),
            Point::new(4.0, -1.0),
            Point::new(1.0, 2.0),
        ])
        .unwrap();
        assert_eq!(box_from_points.min, Point::new(-2.0, -1.0));
        assert_eq!(box_from_points.max, Point::new(4.0, 5.0));
        let merged = Rect::union_all([
            Rect::from_center_size(Point::new(0.0, 0.0), 2.0, 2.0),
            Rect::from_center_size(Point::new(5.0, 0.0), 2.0, 2.0),
        ])
        .unwrap();
        assert_eq!(merged.min, Point::new(-1.0, -1.0));
        assert_eq!(merged.max, Point::new(6.0, 1.0));
    }

    #[test]
    fn anchor_placement_avoids_occupied_and_spreads_multiple_entries() {
        let occupied = vec![Point::new(0.0, 0.0)];
        let first = place_anchor(Point::new(0.0, 0.0), &occupied, 50.0);
        assert!(first.distance_to(Point::new(0.0, 0.0)) >= 50.0);
        let placed = place_anchors(Point::new(10.0, 10.0), &occupied, 50.0, 3);
        assert_eq!(placed.len(), 3);
        for (index, point) in placed.iter().enumerate() {
            assert!(point.distance_to(Point::new(0.0, 0.0)) >= 50.0);
            for other in placed.iter().skip(index + 1) {
                assert!(point.distance_to(*other) >= 50.0);
            }
        }
    }

    #[test]
    fn rendered_position_anchors_preserve_clear_positions_and_offset_collisions() {
        let occupied = vec![Point::new(200.0, 0.0)];
        let positions = [
            Point::new(10.0, 20.0),
            Point::new(10.0, 20.0),
            Point::new(200.0, 0.0),
        ];
        let anchors = place_anchors_at_positions(&positions, &occupied, 40.0);
        assert_eq!(anchors[0], Point::new(10.0, 20.0));
        assert!(anchors[1].distance_to(anchors[0]) >= 40.0);
        assert!(anchors[2].distance_to(occupied[0]) >= 40.0);
        for (index, point) in anchors.iter().enumerate() {
            for other in anchors.iter().skip(index + 1) {
                assert!(point.distance_to(*other) >= 40.0);
            }
        }
    }
}
