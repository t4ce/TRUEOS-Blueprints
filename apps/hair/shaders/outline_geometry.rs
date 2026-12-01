use std::collections::HashMap;

use glam::{Vec2, Vec3};

use super::{Alpha, Camera, Material, Projected, Surface, Vertex};
use crate::outline::ContourSmoothing;

const HULL_WIDTH: f32 = 1.8;
const HULL_COLOR: Vec3 = Vec3::new(0.24, 0.15, 0.28);
const CONTOUR_RADIUS: f32 = 1.5;
// Cosine of the view angle, measured either side of grazing (about 2.3°).
const FACING_FADE: f32 = 0.04;
const DEPTH_BIAS: f32 = 0.001;

struct Edge {
    vertices: [u32; 2],
    faces: [usize; 2],
}

pub(crate) struct ContourEdges {
    triangles: Vec<[u32; 3]>,
    edges: Vec<Edge>,
}

#[derive(Default)]
pub(crate) struct ContourCoverage {
    alpha: Vec<f32>,
    touched: Vec<usize>,
}

impl ContourCoverage {
    pub(crate) fn prepare(&mut self, target: &Surface<'_>) {
        self.alpha.resize(target.depth.len(), 0.0);
    }

    fn add(&mut self, index: usize, alpha: f32) {
        let current = &mut self.alpha[index];
        if *current == 0.0 {
            self.touched.push(index);
        }
        *current = current.max(alpha);
    }

    pub(crate) fn blend(&mut self, target: &mut Surface<'_>, color: Vec3) {
        // Composite the strongest sample once so adjacent caps cannot build up ink.
        for index in self.touched.drain(..) {
            let alpha = std::mem::take(&mut self.alpha[index]);
            target.blend(index, color, alpha);
        }
    }
}

impl ContourEdges {
    pub(crate) fn new(vertices: &[Vertex], triangles: &[[u32; 3]]) -> Self {
        // Weld UV and normal seams for adjacency while keeping the render mesh intact.
        let mut positions = HashMap::new();
        let owners: Vec<_> = vertices
            .iter()
            .enumerate()
            .map(|(index, vertex)| {
                let key = vertex
                    .position
                    .to_array()
                    .map(|coordinate| (coordinate * 100_000.0).round() as i32);
                *positions.entry(key).or_insert(index as u32)
            })
            .collect();

        let mut adjacent = HashMap::<_, ([usize; 2], usize)>::new();
        for (face, &triangle) in triangles.iter().enumerate() {
            let [a, b, c] = triangle.map(|index| vertices[index as usize].position);
            if (b - a).cross(c - a).length_squared() < 1e-20 {
                continue;
            }
            let [a, b, c] = triangle.map(|index| owners[index as usize]);
            if a == b || b == c || c == a {
                continue;
            }
            for mut endpoints in [[a, b], [b, c], [c, a]] {
                endpoints.sort_unstable();
                let (faces, count) = adjacent.entry(endpoints).or_default();
                if let Some(slot) = faces.get_mut(*count) {
                    *slot = face;
                }
                *count += 1;
            }
        }

        // Open rims around eyes and mouth and edges shared by more than two faces
        // cannot define the front/back transition of the contour.
        let mut edges: Vec<_> = adjacent
            .into_iter()
            .filter_map(|(vertices, (faces, count))| {
                (count == 2).then_some(Edge { vertices, faces })
            })
            .collect();
        edges.sort_unstable_by_key(|edge| edge.vertices);
        Self {
            triangles: triangles.to_vec(),
            edges,
        }
    }
}

impl Surface<'_> {
    pub(crate) fn outline_hull(
        &mut self,
        camera: Camera,
        vertices: &[Vertex],
        triangles: &[[u32; 3]],
    ) {
        let projected: Vec<_> = vertices
            .iter()
            .map(|vertex| {
                let inset = Vec3::new(
                    vertex.normal.dot(camera.right) * HULL_WIDTH,
                    -vertex.normal.dot(camera.up) * HULL_WIDTH,
                    -DEPTH_BIAS,
                );
                Projected {
                    position: camera.project(vertex.position) + inset,
                    normal: Vec3::ZERO,
                    shade: 1.0,
                    uv: Vec2::ZERO,
                }
            })
            .collect();
        let material = Material {
            texture: None,
            factor: HULL_COLOR.extend(1.0),
            alpha: Alpha::Opaque,
            double_sided: false,
            finish: None,
        };

        for triangle in triangles {
            let [a, b, c] = triangle.map(|index| projected[index as usize]);
            // Reverse the winding so the rasterizer keeps the shell's back faces.
            self.triangle([a, c, b], &material, None, Vec3::ZERO);
        }
    }

    pub(crate) fn outline_contour(
        &mut self,
        camera: Camera,
        vertices: &[Vertex],
        edges: &ContourEdges,
        smoothing: ContourSmoothing,
        coverage: &mut ContourCoverage,
    ) {
        let fade_at_grazing = smoothing != ContourSmoothing::SoftStroke;
        let soft_stroke = smoothing != ContourSmoothing::AngleFade;
        let projected: Vec<_> = vertices
            .iter()
            .map(|vertex| camera.project(vertex.position))
            .collect();
        let facing: Vec<_> = edges
            .triangles
            .iter()
            .map(|triangle| {
                let [a, b, c] = triangle.map(|index| vertices[index as usize].position);
                let normal = (b - a).cross(c - a);
                if fade_at_grazing {
                    front_weight(normal.normalize_or_zero().dot(camera.toward))
                } else {
                    f32::from(u8::from(normal.dot(camera.toward) > 0.0))
                }
            })
            .collect();
        for edge in &edges.edges {
            let [first, second] = edge.faces;
            let visibility = (facing[first] - facing[second]).abs();
            if visibility > 0.0 {
                let [start, end] = edge.vertices.map(|index| projected[index as usize]);
                self.contour_segment(start, end, visibility, soft_stroke, coverage);
            }
        }
    }

    fn contour_segment(
        &self,
        start: Vec3,
        end: Vec3,
        visibility: f32,
        soft_stroke: bool,
        coverage: &mut ContourCoverage,
    ) {
        let segment = (end - start).truncate();
        let length_squared = segment.length_squared();
        if length_squared <= f32::EPSILON {
            return;
        }
        let length = length_squared.sqrt();
        let inverse_length_squared = length_squared.recip();
        let radius = Vec2::splat(CONTOUR_RADIUS);
        // A rounded segment becomes a dot as it foreshortens. Fade the dot out.
        let strength = if soft_stroke {
            0.68 * smooth_unit(length / CONTOUR_RADIUS) * visibility
        } else {
            0.85 * smooth_unit(length / 0.5) * visibility
        };
        let (xs, ys) = self.pixel_rect(
            start.min(end).truncate() - radius,
            start.max(end).truncate() + radius,
        );
        for y in ys {
            for x in xs.clone() {
                let offset = Vec2::new(x as f32 + 0.5, y as f32 + 0.5) - start.truncate();
                let progress = offset.dot(segment) * inverse_length_squared;
                let on_segment = progress.clamp(0.0, 1.0);
                if !soft_stroke && progress != on_segment {
                    continue;
                }
                let distance = (offset - on_segment * segment).length();
                let across = distance / CONTOUR_RADIUS;
                if across >= 1.0 {
                    continue;
                }
                let index = y * self.width + x;
                let depth = start.z + on_segment * (end.z - start.z) + DEPTH_BIAS;
                if depth > self.depth[index] {
                    let falloff = if soft_stroke {
                        1.0 - across
                    } else {
                        (1.0 - across) / 0.72
                    };
                    coverage.add(index, strength * smooth_unit(falloff));
                }
            }
        }
    }
}

fn front_weight(facing: f32) -> f32 {
    // Equal grazing neighbors cancel. At handoff, the shared face contributes
    // partial coverage to both neighboring contour edges.
    smooth_unit((facing + FACING_FADE) / (2.0 * FACING_FADE))
}

fn smooth_unit(value: f32) -> f32 {
    let value = value.clamp(0.0, 1.0);
    value * value * (3.0 - 2.0 * value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn angular_fade_crosses_the_grazing_angle_without_switching_the_edge_off() {
        const WIDTH: usize = 17;
        const HEIGHT: usize = 11;
        let vertices = [
            Vec3::new(-5.0, 0.0, 0.0),
            Vec3::new(5.0, 0.0, 0.0),
            Vec3::new(0.0, 3.0, 0.0),
            Vec3::new(0.0, 0.0, 3.0),
        ]
        .map(|position| Vertex {
            position,
            normal: Vec3::ZERO,
            uv: Vec2::ZERO,
        });
        let edges = ContourEdges::new(&vertices, &[[0, 1, 2], [1, 0, 3]]);
        let at_angle = |angle: f32, smoothing| {
            let (sin, cos) = angle.sin_cos();
            // Rotating about X leaves the shared edge on the center scanline.
            let camera = Camera {
                right: Vec3::X,
                up: Vec3::new(0.0, cos, -sin),
                toward: Vec3::new(0.0, sin, cos),
                light: Vec3::ZERO,
                center: Vec3::ZERO,
                offset: Vec2::new(8.5, 5.5),
                scale: 1.0,
            };
            let mut pixels = [0; WIDTH * HEIGHT * 4];
            let mut depth = [f32::NEG_INFINITY; WIDTH * HEIGHT];
            let mut target = Surface::new(WIDTH as u32, HEIGHT as u32, &mut pixels, &mut depth);
            let mut coverage = ContourCoverage::default();
            coverage.prepare(&target);
            target.outline_contour(camera, &vertices, &edges, smoothing, &mut coverage);
            coverage.alpha[5 * WIDTH + 8]
        };

        for smoothing in [ContourSmoothing::AngleFade, ContourSmoothing::Combined] {
            let [full, before, at, after, off] =
                [-0.3, -0.001, 0.0, 0.001, 0.3].map(|angle| at_angle(angle, smoothing));
            assert!(full > before && before > at && at > after && after > off);
            assert_eq!(off, 0.0);
            assert!((before - after) < 0.05);
        }
        assert!(at_angle(-0.001, ContourSmoothing::SoftStroke) > 0.6);
        assert_eq!(at_angle(0.001, ContourSmoothing::SoftStroke), 0.0);
    }

    #[test]
    fn soft_caps_feather_beyond_the_end_without_overdrawing_or_piercing_depth() {
        const WIDTH: usize = 16;
        const HEIGHT: usize = 9;
        let mut pixels = [0; WIDTH * HEIGHT * 4];
        let mut depth = [f32::NEG_INFINITY; WIDTH * HEIGHT];
        let mut target = Surface::new(WIDTH as u32, HEIGHT as u32, &mut pixels, &mut depth);
        target.clear();
        let mut coverage = ContourCoverage::default();
        coverage.prepare(&target);
        let start = Vec3::new(4.5, 4.5, 0.25);
        let end = Vec3::new(11.5, 4.5, 0.75);
        let index = |x: usize, y: usize| y * WIDTH + x;
        target.contour_segment(start, end, 1.0, true, &mut coverage);
        let center = coverage.alpha[index(11, 4)];
        let axial = coverage.alpha[index(12, 4)];
        let diagonal = coverage.alpha[index(12, 5)];
        assert!(center > axial && axial > diagonal && diagonal > 0.0);
        assert_eq!(coverage.alpha[index(13, 4)], 0.0);

        let touched = coverage.touched.len();
        target.contour_segment(start, end, 1.0, true, &mut coverage);
        assert_eq!(coverage.alpha[index(11, 4)], center);
        assert_eq!(coverage.touched.len(), touched);
        coverage.blend(&mut target, Vec3::ZERO);

        let blocker = index(12, 4);
        target.depth[blocker] = 0.8;
        target.contour_segment(start, end, 1.0, true, &mut coverage);
        assert_eq!(coverage.alpha[blocker], 0.0);
        assert_eq!(target.depth[blocker], 0.8);
        assert_eq!(target.depth[index(11, 4)], f32::NEG_INFINITY);
    }
}
