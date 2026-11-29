use glam::{Vec2, Vec3};

const CENTER: Vec2 = Vec2::new(-0.075, 1.148);
const RADIUS: f32 = 0.024;
const FRONT_Z: f32 = -0.04;

pub(super) fn overlaps(points: [Vec3; 3]) -> bool {
    let [a, b, c] = points;
    let min = a.min(b).min(c);
    let max = a.max(b).max(c);
    let padding = RADIUS + 0.004;
    min.z < FRONT_Z
        && min.x < CENTER.x + padding
        && max.x > CENTER.x - padding
        && min.y < CENTER.y + padding
        && max.y > CENTER.y - padding
}

pub(super) fn coverage(point: Vec3, [u, v]: [Vec3; 2]) -> [f32; 2] {
    let point_xy = point.truncate();
    let padding = RADIUS + 0.004;
    if point.z >= FRONT_Z || (point_xy - CENTER).abs().max_element() >= padding {
        return [0.0; 2];
    }

    // The badge is projected onto the front of the bind mesh, so it takes
    // the shirt's shape and stays in place as the torso moves.
    let sample = |offset: Vec2| (point_xy + offset - CENTER) / RADIUS;
    let [u, v] = [u.truncate() * 0.25, v.truncate() * 0.25];
    let mut coverage = [0.0; 2];
    for p in [-u - v, u - v, -u + v, u + v].map(sample) {
        let r_squared = p.length_squared();
        if r_squared < 1.0 {
            let ink = r_squared >= 0.81 * 0.81 || lightning(p);
            coverage[usize::from(ink)] += 0.25;
        }
    }
    coverage
}

fn lightning(p: Vec2) -> bool {
    let in_triangle = |a: Vec2, b: Vec2, c: Vec2| {
        (b - a).perp_dot(p - a) >= 0.0
            && (c - b).perp_dot(p - b) >= 0.0
            && (a - c).perp_dot(p - c) >= 0.0
    };
    in_triangle(
        Vec2::new(-0.44, -0.13),
        Vec2::new(0.05, -0.13),
        Vec2::new(0.34, 0.64),
    ) || in_triangle(
        Vec2::new(-0.34, -0.63),
        Vec2::new(0.44, 0.13),
        Vec2::new(-0.05, 0.13),
    )
}
