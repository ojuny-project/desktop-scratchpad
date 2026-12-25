use crate::core::geometry::{Disc, Point, Rect};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NodeMetrics {
    pub footprint_width: f64,
    pub footprint_height: f64,
}

impl NodeMetrics {
    pub const CLEARANCE_RATIO: f64 = 0.25;
    pub const BAND_HALF_HEIGHT_RATIO: f64 = 0.6;
    pub const HYSTERESIS_MARGIN_RATIO: f64 = 0.1;
    pub const ANGULAR_MARGIN_RATIO: f64 = 0.08;

    pub fn from_theme(icon_size: f64, label_width: f64, label_height: f64, padding: f64) -> Self {
        let icon_size = icon_size.max(0.0);
        let label_width = label_width.max(0.0);
        let label_height = label_height.max(0.0);
        let padding = padding.max(0.0);
        let width = icon_size.max(label_width) + 2.0 * padding;
        let height = icon_size + label_height + 3.0 * padding;
        Self {
            footprint_width: width.max(f64::MIN_POSITIVE),
            footprint_height: height.max(f64::MIN_POSITIVE),
        }
    }

    pub fn from_footprint(width: f64, height: f64) -> Self {
        Self {
            footprint_width: width.max(f64::MIN_POSITIVE),
            footprint_height: height.max(f64::MIN_POSITIVE),
        }
    }

    pub fn scaled(self, scale: f64) -> Self {
        let scale = scale.max(f64::MIN_POSITIVE);
        Self {
            footprint_width: (self.footprint_width * scale).max(f64::MIN_POSITIVE),
            footprint_height: (self.footprint_height * scale).max(f64::MIN_POSITIVE),
        }
    }

    pub fn radius(&self) -> f64 {
        self.footprint_width.hypot(self.footprint_height) / 2.0
    }

    pub fn clearance(&self) -> f64 {
        self.radius() * Self::CLEARANCE_RATIO
    }

    pub fn footprint_rect(&self, center: Point) -> Rect {
        Rect::from_center_size(center, self.footprint_width, self.footprint_height)
    }

    pub fn footprint_disc(&self, center: Point) -> Disc {
        Disc::new(center, self.radius())
    }

    pub fn band_half_width(&self) -> f64 {
        (self.footprint_height * Self::BAND_HALF_HEIGHT_RATIO).max(self.footprint_width * 0.25)
    }

    pub fn hysteresis_margin(&self) -> f64 {
        self.band_half_width() * Self::HYSTERESIS_MARGIN_RATIO
    }

    pub fn ring_min_separation(&self) -> f64 {
        (2.0 * self.escape_boundary()).max(self.footprint_height + self.clearance())
    }

    pub fn capture_boundary(&self) -> f64 {
        let base = self.band_half_width().max(f64::MIN_POSITIVE);
        let margin = self.threshold_margin(base);
        (base - margin).max(f64::MIN_POSITIVE)
    }

    pub fn escape_boundary(&self) -> f64 {
        let base = self.band_half_width().max(f64::MIN_POSITIVE);
        let margin = self.threshold_margin(base);
        base + margin
    }

    fn threshold_margin(&self, base: f64) -> f64 {
        let margin = self.hysteresis_margin();
        let clamped = if margin > 0.0 {
            margin.min(base / 2.0)
        } else {
            base / 4.0
        };
        clamped.max(f64::MIN_POSITIVE)
    }

    pub fn angular_margin(&self, angular_gap: f64) -> f64 {
        let gap = angular_gap.abs();
        (gap * Self::ANGULAR_MARGIN_RATIO).min(gap / 2.0)
    }

    pub fn reorder_angle_threshold(&self, angular_gap: f64) -> f64 {
        let gap = angular_gap.abs();
        gap / 2.0 + self.angular_margin(gap)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_metrics_scale_footprint_and_collision_radius() {
        let base = NodeMetrics::from_theme(32.0, 90.0, 18.0, 6.0);
        assert_eq!(base.footprint_width, 102.0);
        assert_eq!(base.footprint_height, 68.0);
        let scaled = base.scaled(2.0);
        assert_eq!(scaled.footprint_width, 204.0);
        assert_eq!(scaled.footprint_height, 136.0);
        assert!((scaled.radius() - base.radius() * 2.0).abs() < 1e-12);
        assert!((base.clearance() - base.radius() * NodeMetrics::CLEARANCE_RATIO).abs() < 1e-12);
    }

    #[test]
    fn ring_boundaries_are_positive_and_ordered() {
        let metrics = NodeMetrics::from_footprint(60.0, 80.0);
        assert!(metrics.capture_boundary() > 0.0);
        assert!(metrics.escape_boundary() > metrics.capture_boundary());
    }

    #[test]
    fn angular_margin_is_bounded_by_half_the_gap() {
        let metrics = NodeMetrics::from_footprint(60.0, 80.0);
        let gap = std::f64::consts::PI / 3.0;
        let margin = metrics.angular_margin(gap);
        assert!(margin > 0.0);
        assert!(margin <= gap / 2.0);
        assert!((metrics.reorder_angle_threshold(gap) - (gap / 2.0 + margin)).abs() < 1e-12);
    }
}
