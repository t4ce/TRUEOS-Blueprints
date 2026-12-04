use std::f32::consts::FRAC_1_SQRT_2;

use glam::{Mat4, Vec2, Vec3, Vec4};

use super::{camera_projection::is_perspective, poke_ball};

const RADIUS: f32 = poke_ball::RADIUS;
// A rational quadratic quarter-circle, revolved around its vertical axis.
const MERIDIAN: [(Vec2, f32); 3] = [
    (Vec2::new(0.0, RADIUS), 1.0),
    (Vec2::splat(RADIUS), FRAC_1_SQRT_2),
    (Vec2::new(RADIUS, 0.0), 1.0),
];
const MAX_ROWS: u32 = 512;
const QUAD_CAPACITY: u32 = 16_384;
pub(super) const VERTEX_CAPACITY: usize = 4 * QUAD_CAPACITY as usize;

#[derive(Clone, Copy)]
pub(super) struct Vertex {
    pub(super) clip: Vec3,
    pub(super) normal: Vec3,
}

fn meridian(t: f32) -> Vec2 {
    let s = 1.0 - t;
    let [a, b, c] = [s * s, 2.0 * s * t, t * t];
    let [(p, wp), (q, wq), (r, wr)] = MERIDIAN;
    (a * wp * p + b * wq * q + c * wr * r) / (a * wp + b * wq + c * wr)
}

struct Sphere {
    projection: Mat4,
    inverse: Mat4,
    center: Vec3,
    radius: f32,
    eye: Option<Vec3>,
    back: Vec3,
}

impl Sphere {
    fn sample(&self, x: f32, y: f32) -> Option<Vertex> {
        let near = self.inverse.project_point3(Vec3::new(x, y, 0.0));
        let direction = match self.eye {
            Some(eye) => (near - eye).try_normalize()?,
            None => -self.back,
        };
        let offset = self.center - near;
        let closest = offset.dot(direction);
        let discriminant = self.radius * self.radius - offset.cross(direction).length_squared();
        if discriminant < 0.0 {
            return None;
        }
        let reach = discriminant.sqrt();
        let depth = closest - reach;
        let depth = if depth >= 0.0 { depth } else { closest + reach };
        if depth < 0.0 {
            return None;
        }
        let local = depth * direction - offset;
        let clip = self.projection.project_point3(self.center + local);
        (0.0..=1.0).contains(&clip.z).then(|| Vertex {
            clip,
            normal: local.normalize(),
        })
    }

    fn span(&self, y: f32, min: f32, max: f32) -> Option<[f32; 2]> {
        let origin = self.inverse * Vec4::new(0.0, y, 0.0, 1.0);
        let step = self.inverse.x_axis;
        // The ray/sphere discriminant is a quadratic in horizontal screen
        // position. Its two roots are the exact projected silhouette of a row.
        let (a, b, c) = if let Some(eye) = self.eye {
            let offset = self.center - eye;
            let p = origin.truncate() - eye * origin.w;
            let q = step.truncate() - eye * step.w;
            let k = offset.length_squared() - self.radius * self.radius;
            let pd = p.dot(offset);
            let qd = q.dot(offset);
            (
                qd * qd - k * q.length_squared(),
                pd * qd - k * p.dot(q),
                pd * pd - k * p.length_squared(),
            )
        } else {
            let p = (origin.truncate() / origin.w - self.center).cross(self.back);
            let q = (step.truncate() / origin.w).cross(self.back);
            (
                -q.length_squared(),
                -p.dot(q),
                self.radius * self.radius - p.length_squared(),
            )
        };
        if a >= 0.0 {
            // A sphere that crosses the camera plane has no bounded ellipse.
            return Some([min, max]);
        }
        let discriminant = b * b - a * c;
        if discriminant <= 0.0 {
            return None;
        }
        let root = discriminant.sqrt();
        let left = ((-b + root) / a).max(min);
        let right = ((-b - root) / a).min(max);
        (right > left).then_some([left, right])
    }
}

pub(super) fn rasterize(
    view_projection: Mat4,
    inverse: Mat4,
    view: Mat4,
    viewport: (u32, u32),
    center: Vec3,
    mut emit: impl FnMut([Vertex; 4], bool),
) {
    let (width, height) = viewport;
    if width == 0 || height == 0 {
        return;
    }
    let radius = meridian(0.5).length();
    let sphere = Sphere {
        projection: view_projection,
        inverse,
        center,
        radius,
        eye: is_perspective(view_projection).then(|| view.inverse().w_axis.truncate()),
        back: view.row(2).truncate(),
    };
    let size = Vec2::new(width as f32, height as f32);
    let low = Vec2::splat(-1.0);
    let high = Vec2::ONE;
    let mut bounds = [high, low];
    let right = view.row(0).truncate();
    let up = view.row(1).truncate();
    'bounds: for z in [-1.0, 1.0] {
        for y in [-1.0, 1.0] {
            for x in [-1.0, 1.0] {
                let point = center + radius * (x * right + y * up + z * sphere.back);
                let clip = view_projection * point.extend(1.0);
                if clip.w <= 0.0 {
                    bounds = [low, high];
                    break 'bounds;
                }
                let xy = (clip.truncate() / clip.w).truncate();
                bounds[0] = bounds[0].min(xy);
                bounds[1] = bounds[1].max(xy);
            }
        }
    }
    let [lo, hi] = bounds.map(|point| (point.clamp(low, high) * 0.5 + 0.5) * size);
    let y_first = lo.y.floor() as u32;
    let y_last = hi.y.ceil() as u32;
    let row_step = (y_last - y_first).div_ceil(MAX_ROWS).max(1);
    let rows = (y_last - y_first).div_ceil(row_step).max(1);
    let columns = QUAD_CAPACITY / rows - 3;
    let span_width = ((hi.x - lo.x) / columns as f32).max(4.0) * 2.0 / size.x;
    let min = lo.x * 2.0 / size.x - 1.0;
    let max = hi.x * 2.0 / size.x - 1.0;

    for row in (y_first..y_last).step_by(row_step as usize) {
        let bottom = row as f32 * 2.0 / size.y - 1.0;
        let top = row.saturating_add(row_step).min(y_last) as f32 * 2.0 / size.y - 1.0;
        let y = (bottom + top) * 0.5;
        let Some([left, right]) = sphere.span(y, min, max) else {
            continue;
        };
        let columns = ((right - left) / span_width).ceil() as u32;
        for column in 0..columns {
            let a = left + column as f32 * span_width;
            let b = (a + span_width).min(right);
            if b <= a {
                continue;
            }
            let mid = (a + b) * 0.5;
            let Some(middle) = sphere.sample(mid, y) else {
                continue;
            };
            let first = sphere.sample(a + (b - a) * 0.001, y).unwrap_or(middle);
            let last = sphere.sample(b - (b - a) * 0.001, y).unwrap_or(middle);
            let mut draw = |lo: f32, hi: f32, first: Vertex, last: Vertex, red| {
                let corners = [
                    (lo, bottom, first),
                    (hi, bottom, last),
                    (lo, top, first),
                    (hi, top, last),
                ];
                emit(
                    corners.map(|(x, y, v)| Vertex {
                        clip: Vec3::new(x, y, v.clip.z),
                        normal: v.normal,
                    }),
                    red,
                );
            };
            let red = |v: Vertex| v.normal.y >= 0.0;
            if red(first) == red(middle) && red(last) == red(middle) {
                draw(a, b, first, last, red(middle));
            } else {
                // Solve the color seam along the span without putting a mesh
                // edge on the sphere or requiring colors to blend across it.
                let mut split = |a, b, first, last| {
                    if red(first) == red(last) {
                        draw(a, b, first, last, red(first));
                        return;
                    }
                    let mut lo = a;
                    let mut hi = b;
                    let mut seam = first;
                    for _ in 0..8 {
                        let x = (lo + hi) * 0.5;
                        seam = sphere.sample(x, y).unwrap_or(middle);
                        if red(seam) == red(first) {
                            lo = x
                        } else {
                            hi = x
                        }
                    }
                    let x = (lo + hi) * 0.5;
                    draw(a, x, first, seam, red(first));
                    draw(x, b, seam, last, red(last));
                };
                if red(first) == red(last) {
                    split(a, mid, first, middle);
                    split(mid, b, middle, last);
                } else {
                    split(a, b, first, last);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::camera::rh::proj::directx::{orthographic, perspective};

    #[test]
    fn rational_meridian_is_an_exact_circle_profile() {
        for sample in 0..=16 {
            let point = meridian(sample as f32 / 16.0);
            assert!((point.length() - RADIUS).abs() < 1e-8);
        }
    }

    #[test]
    fn both_cameras_draw_analytic_normals_depth_and_hemispheres() {
        for projection in [
            orthographic(-0.4, 0.4, -0.3, 0.3, 0.01, 20.0),
            perspective(0.65, 4.0 / 3.0, 0.01, 20.0),
        ] {
            let inverse = projection.inverse();
            let center = Vec3::new(0.02, -0.03, -1.0);
            let mut hemispheres = [0, 0];
            rasterize(
                projection,
                inverse,
                Mat4::IDENTITY,
                (800, 600),
                center,
                |quad, red| {
                    hemispheres[usize::from(red)] += 1;
                    assert!(quad[0].clip.x < quad[1].clip.x && quad[0].clip.y < quad[2].clip.y);
                    for vertex in quad {
                        assert!(vertex.normal.is_normalized());
                        assert!(vertex.normal.z >= 0.0);
                        assert!((0.0..1.0).contains(&vertex.clip.z));
                        let hit = center + vertex.normal * RADIUS;
                        assert!((projection.project_point3(hit).z - vertex.clip.z).abs() < 1e-6);
                    }
                },
            );
            assert!(hemispheres.iter().all(|count| *count > 50));
        }
    }

    #[test]
    fn a_magnified_sphere_stays_within_capacity() {
        let projection = perspective(0.65, 1.0, 0.01, 20.0);
        let mut count = 0;
        rasterize(
            projection,
            projection.inverse(),
            Mat4::IDENTITY,
            (1600, 1600),
            Vec3::new(0.0, 0.0, -0.11),
            |_, _| count += 4,
        );
        assert!(count > VERTEX_CAPACITY / 2 && count <= VERTEX_CAPACITY);
    }
}
