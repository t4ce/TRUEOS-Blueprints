use std::collections::HashMap;

use glam::{Vec2, Vec3};

use super::{Alpha, Camera, Material, Projected, Surface, Vertex};

const HULL_WIDTH: f32 = 1.8;
const HULL_COLOR: Vec3 = Vec3::new(0.24, 0.15, 0.28);
const CONTOUR_RADIUS: f32 = 1.5;
const CONTOUR_COLOR: Vec3 = Vec3::new(0.24, 0.14, 0.29);
const DEPTH_BIAS: f32 = 0.001;

struct Edge {
    vertices: [u32; 2],
    faces: [usize; 2],
}

pub(crate) struct ContourEdges {
    triangles: Vec<[u32; 3]>,
    edges: Vec<Edge>,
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
    ) {
        let projected: Vec<_> = vertices
            .iter()
            .map(|vertex| camera.project(vertex.position))
            .collect();
        let facing: Vec<_> = edges
            .triangles
            .iter()
            .map(|triangle| {
                let [a, b, c] = triangle.map(|index| projected[index as usize]);
                (b - a).truncate().perp_dot((c - a).truncate()) < 0.0
            })
            .collect();
        for edge in &edges.edges {
            let [first, second] = edge.faces;
            if facing[first] != facing[second] {
                let [start, end] = edge.vertices.map(|index| projected[index as usize]);
                self.contour_segment(start, end);
            }
        }
    }

    fn contour_segment(&mut self, start: Vec3, end: Vec3) {
        let segment = (end - start).truncate();
        let length_squared = segment.length_squared();
        if length_squared < 0.125_f32.powi(2) {
            return;
        }
        let inverse_length_squared = length_squared.recip();
        let inverse_radius_length = (CONTOUR_RADIUS * length_squared.sqrt()).recip();
        let radius = Vec2::splat(CONTOUR_RADIUS);
        let (xs, ys) = self.pixel_rect(
            start.min(end).truncate() - radius,
            start.max(end).truncate() + radius,
        );
        for y in ys {
            for x in xs.clone() {
                let offset = Vec2::new(x as f32 + 0.5, y as f32 + 0.5) - start.truncate();
                let progress = offset.dot(segment) * inverse_length_squared;
                let across = offset.perp_dot(segment).abs() * inverse_radius_length;
                if !(0.0..=1.0).contains(&progress) || across >= 1.0 {
                    continue;
                }
                let index = y * self.width + x;
                let depth = start.z + progress * (end.z - start.z) + DEPTH_BIAS;
                if depth > self.depth[index] {
                    let fade = ((across - 0.28) / 0.72).clamp(0.0, 1.0);
                    let alpha = 0.85 * (1.0 - fade * fade * (3.0 - 2.0 * fade));
                    self.blend(index, CONTOUR_COLOR, alpha);
                }
            }
        }
    }
}
