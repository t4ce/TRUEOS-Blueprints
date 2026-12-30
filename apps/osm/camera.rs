const STEPS_PER_LEVEL: i32 = 4;
const MAX_LEVEL: u8 = 19;

#[derive(Clone, Copy)]
pub(crate) struct Map {
    pub(crate) x: f64,
    pub(crate) y: f64,
    pub(crate) zoom: u8,
    pub(crate) local_steps: i8,
    /// Clockwise map rotation in radians. The geographic center is unchanged.
    pub(crate) rotation: f32,
}

impl Map {
    pub(crate) fn new(lat: f64, lon: f64, zoom: u8) -> Self {
        let world = 256.0 * 2f64.powi(i32::from(zoom));
        let lat = lat.clamp(-85.05112878, 85.05112878).to_radians();
        let x = (lon + 180.0) / 360.0 * world;
        let y = (1.0 - (lat.tan() + 1.0 / lat.cos()).ln() / std::f64::consts::PI) / 2.0 * world;
        Self {
            x: x.rem_euclid(world),
            y: y.clamp(0.0, world),
            zoom,
            local_steps: 0,
            rotation: 0.0,
        }
    }

    pub(crate) fn rotate(&mut self, delta: f32) -> bool {
        if !delta.is_finite() || delta == 0.0 {
            return false;
        }
        let next = (self.rotation + delta).rem_euclid(core::f32::consts::TAU);
        let changed = next != self.rotation;
        self.rotation = next;
        changed
    }

    pub(crate) fn rotate_from_pointer(
        &mut self,
        width: u32,
        map_height: u32,
        from: (i32, i32),
        to: (i32, i32),
    ) -> bool {
        let center_x = f64::from(width) * 0.5;
        let center_y = f64::from(map_height) * 0.5;
        let ax = f64::from(from.0) - center_x;
        let ay = f64::from(from.1) - center_y;
        let bx = f64::from(to.0) - center_x;
        let by = f64::from(to.1) - center_y;
        // Tiny gestures beside the pivot have no stable angle. Waiting until
        // both samples are clear of the center also avoids a jump when the
        // pointer enters a captured drag just beside the axis.
        if ax * ax + ay * ay < 16.0 || bx * bx + by * by < 16.0 {
            return false;
        }
        let delta = (ax * by - ay * bx).atan2(ax * bx + ay * by);
        self.rotate(delta as f32)
    }

    pub(crate) fn display_zoom(self) -> f64 {
        f64::from(self.zoom) + f64::from(self.local_steps) / f64::from(STEPS_PER_LEVEL)
    }

    pub(crate) fn tile_scale(self) -> f64 {
        2f64.powf(f64::from(self.local_steps) / f64::from(STEPS_PER_LEVEL))
    }

    pub(crate) fn world_size(self) -> f64 {
        256.0 * 2f64.powf(self.display_zoom())
    }

    #[cfg(test)]
    pub(crate) fn zoom(&mut self, delta: i32) -> bool {
        self.zoom_at(delta, 0.0, 0.0)
    }

    /// Each detent changes the display by a quarter level. A batched report
    /// has the same effect as its individual detents at a fixed anchor.
    pub(crate) fn zoom_at(&mut self, delta: i32, offset_x: f64, offset_y: f64) -> bool {
        let level_steps = i32::from(self.zoom) * STEPS_PER_LEVEL;
        let before = level_steps + i32::from(self.local_steps);
        let next = before
            .saturating_add(delta)
            .clamp(0, i32::from(MAX_LEVEL) * STEPS_PER_LEVEL);
        if next == before {
            return false;
        }

        // Change the tile level only after moving a full level away from it.
        // The signed remainder keeps partial steps on either side of it.
        let relative = next - level_steps;
        self.zoom = (i32::from(self.zoom) + relative / STEPS_PER_LEVEL) as u8;
        self.local_steps = (relative % STEPS_PER_LEVEL) as i8;

        let scale = 2f64.powf(f64::from(next - before) / f64::from(STEPS_PER_LEVEL));
        let world = self.world_size();
        let (offset_x, offset_y) = rotate_vector(offset_x, offset_y, -f64::from(self.rotation));
        self.x = scale_about(self.x, offset_x, scale).rem_euclid(world);
        self.y = scale_about(self.y, offset_y, scale).clamp(0.0, world);
        true
    }

    pub(crate) fn pan(&mut self, dx: i32, dy: i32) -> bool {
        if dx == 0 && dy == 0 {
            return false;
        }
        let world = self.world_size();
        let (dx, dy) = rotate_vector(f64::from(dx), f64::from(dy), -f64::from(self.rotation));
        let x = (self.x - dx).rem_euclid(world);
        let y = (self.y - dy).clamp(0.0, world);
        let changed = x != self.x || y != self.y;
        self.x = x;
        self.y = y;
        changed
    }

    pub(crate) fn coordinates_at(
        self,
        width: u32,
        map_height: u32,
        x: i32,
        y: i32,
    ) -> Option<(f64, f64)> {
        if !(0..width as i32).contains(&x) || !(0..map_height as i32).contains(&y) {
            return None;
        }
        let world = self.world_size();
        let (offset_x, offset_y) = rotate_vector(
            f64::from(x) - f64::from(width) * 0.5,
            f64::from(y) - f64::from(map_height) * 0.5,
            -f64::from(self.rotation),
        );
        let px = (self.x + offset_x).rem_euclid(world);
        let py = self.y + offset_y;
        if !(0.0..=world).contains(&py) {
            return None;
        }
        let lon = px / world * 360.0 - 180.0;
        let lat = (std::f64::consts::PI * (1.0 - 2.0 * py / world))
            .sinh()
            .atan()
            .to_degrees();
        Some((lon, lat))
    }
}

pub(crate) fn rotate_vector(x: f64, y: f64, radians: f64) -> (f64, f64) {
    let (sin, cos) = radians.sin_cos();
    (cos * x - sin * y, sin * x + cos * y)
}

fn scale_about(value: f64, offset: f64, scale: f64) -> f64 {
    let value = value * scale + offset * (scale - 1.0);
    let rounded = value.round();
    // Keep an exact pixel from falling just below an integer boundary after a
    // fractional zoom round trip.
    if (value - rounded).abs() <= value.abs().max(1.0) * f64::EPSILON * 16.0 {
        rounded
    } else {
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coalesced_detents_match_individual_events_across_tile_levels() {
        let mut batch = Map::new(0.0, 0.0, 8);
        let mut individual = batch;
        for delta in [3i32, 10, -2, -17, 8] {
            assert!(batch.zoom_at(delta, 55.0, -87.0));
            for _ in 0..delta.abs() {
                assert!(individual.zoom_at(delta.signum(), 55.0, -87.0));
            }
            assert_eq!(batch.zoom, individual.zoom);
            assert_eq!(batch.local_steps, individual.local_steps);
            assert!((batch.x - individual.x).abs() < 1e-8);
            assert!((batch.y - individual.y).abs() < 1e-8);
        }
    }

    #[test]
    fn off_center_zoom_keeps_the_point_under_the_cursor() {
        let mut map = Map::new(0.0, 0.0, 8);
        let initial = map;
        let (offset_x, offset_y) = (193.0, -119.0);
        let point_at_cursor = |map: Map| {
            (
                (map.x + offset_x) / map.world_size(),
                (map.y + offset_y) / map.world_size(),
            )
        };
        let before = point_at_cursor(map);
        assert!(map.zoom_at(5, offset_x, offset_y));
        let after = point_at_cursor(map);
        assert!((before.0 - after.0).abs() < 1e-12);
        assert!((before.1 - after.1).abs() < 1e-12);
        assert!(map.zoom_at(-5, offset_x, offset_y));
        assert_eq!((map.x, map.y), (initial.x, initial.y));
        assert_eq!(map.display_zoom(), initial.display_zoom());
    }

    #[test]
    fn navigation_wraps_longitude_and_stops_at_latitude_and_zoom_bounds() {
        let mut map = Map::new(0.0, 180.0, 0);
        assert!(map.pan(17, i32::MAX));
        assert_eq!((map.x, map.y), (239.0, 0.0));
        assert!(!map.pan(256, 1));
        assert!(!map.pan(0, 0));
        assert!(!map.zoom_at(i32::MIN, 120.0, -50.0));
        assert!(map.pan(-17, i32::MIN));
        assert_eq!((map.x, map.y), (0.0, 256.0));
        assert!(map.zoom_at(i32::MAX, 0.0, 100.0));
        assert_eq!((map.zoom, map.local_steps), (MAX_LEVEL, 0));
        assert_eq!(map.y, map.world_size());
        assert!(!map.zoom_at(1, -40.0, 80.0));
    }

    #[test]
    fn pointer_drag_rotates_without_a_center_jump() {
        let mut map = Map::new(51.471336, 13.827807, 17);
        assert!(!map.rotate_from_pointer(512, 512, (256, 256), (400, 256)));
        assert!(map.rotate_from_pointer(512, 512, (256, 100), (400, 256)));
        assert!((map.rotation - std::f32::consts::FRAC_PI_2).abs() < 1e-6);
    }

    #[test]
    fn rotated_navigation_keeps_pointer_anchors_and_screen_drag_directions() {
        let mut map = Map::new(51.471336, 13.827807, 17);
        assert!(map.rotate(std::f32::consts::FRAC_PI_2));

        let cursor = (411, 173);
        let before = map.coordinates_at(512, 512, cursor.0, cursor.1).unwrap();
        assert!(map.zoom_at(4, f64::from(cursor.0 - 256), f64::from(cursor.1 - 256)));
        let after = map.coordinates_at(512, 512, cursor.0, cursor.1).unwrap();
        assert!((before.0 - after.0).abs() < 1e-9);
        assert!((before.1 - after.1).abs() < 1e-9);

        let origin = Map::new(51.471336, 13.827807, 17);
        let mut dragged = origin;
        let rotation = dragged.rotation;
        dragged.rotation = std::f32::consts::FRAC_PI_2;
        let world_before = dragged.x;
        assert!(dragged.pan(37, 0));
        assert!((dragged.x - world_before).abs() < 1e-4);
        assert!(dragged.y != origin.y);
        let moved = dragged.coordinates_at(512, 512, 256, 256).unwrap();
        let initial = origin.coordinates_at(512, 512, 256, 256).unwrap();
        assert!((moved.0 - initial.0).abs() < 1e-6);
        assert!((moved.1 - initial.1).abs() > 1e-5);
        dragged.rotation = rotation;
    }
}
