//! Selective skin contours shared by the Hair study and EmoModel.

use std::collections::HashMap;

use glam::Vec3;

use crate::SKIN_SRGB;

pub const MIN_LEVEL: u8 = 2;
pub const MAX_LEVEL: u8 = 5;
pub const SOFT_RADIUS_PX: f32 = 1.5;
const BRIGHTNESS: [f32; 4] = [0.62, 0.75, 0.87, 1.0];
// Cosine of the view angle on either side of grazing, about 2.3°.
const FACING_FADE: f32 = 0.04;

pub fn next_level(level: u8) -> u8 {
    if (MIN_LEVEL..MAX_LEVEL).contains(&level) {
        level + 1
    } else {
        MIN_LEVEL
    }
}

pub fn skin_color(level: u8) -> [u8; 3] {
    let brightness = BRIGHTNESS[usize::from(level.clamp(MIN_LEVEL, MAX_LEVEL) - MIN_LEVEL)];
    SKIN_SRGB.map(|channel| (f32::from(channel) * brightness).round() as u8)
}

struct Edge {
    vertices: [u32; 2],
    faces: [usize; 2],
}

pub struct ContourEdges {
    triangles: Vec<[u32; 3]>,
    edges: Vec<Edge>,
}

impl ContourEdges {
    pub fn new(triangles: &[[u32; 3]], bind: impl Fn(u32) -> Vec3) -> Self {
        // Weld UV and normal seams for adjacency while keeping the render mesh intact.
        let mut sources = triangles.as_flattened().to_vec();
        sources.sort_unstable();
        sources.dedup();
        let mut positions = HashMap::new();
        let owners: HashMap<_, _> = sources
            .into_iter()
            .map(|index| {
                let key = bind(index)
                    .to_array()
                    .map(|coordinate| (coordinate * 100_000.0).round() as i32);
                (index, *positions.entry(key).or_insert(index))
            })
            .collect();

        let mut adjacent = HashMap::<_, ([usize; 2], usize)>::new();
        for (face, &triangle) in triangles.iter().enumerate() {
            let [a, b, c] = triangle.map(&bind);
            if (b - a).cross(c - a).length_squared() < 1e-20 {
                continue;
            }
            let [a, b, c] = triangle.map(|index| owners[&index]);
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

        // Only a manifold edge with a face on each side can define the transition.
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

    pub fn edge_count(&self) -> usize {
        self.edges.len()
    }

    pub fn visible_edges(
        &self,
        position: impl Fn(u32) -> Vec3,
        view_back: Vec3,
        angular_fade: bool,
    ) -> impl Iterator<Item = ([u32; 2], f32)> + '_ {
        let facing: Vec<_> = self
            .triangles
            .iter()
            .map(|triangle| {
                let [a, b, c] = triangle.map(&position);
                let normal = (b - a).cross(c - a);
                if angular_fade {
                    let facing = normal.normalize_or_zero().dot(view_back);
                    smooth_unit((facing + FACING_FADE) / (2.0 * FACING_FADE))
                } else {
                    f32::from(u8::from(normal.dot(view_back) > 0.0))
                }
            })
            .collect();
        self.edges.iter().filter_map(move |edge| {
            // Equal grazing neighbors cancel. At handoff, the shared face
            // contributes partial coverage to both neighboring contour edges.
            let [first, second] = edge.faces;
            let visibility = (facing[first] - facing[second]).abs();
            (visibility > 0.0).then_some((edge.vertices, visibility))
        })
    }
}

pub fn soft_strength(length_px: f32, visibility: f32) -> f32 {
    // A rounded segment becomes a dot as it foreshortens. Fade the dot out.
    0.68 * smooth_unit(length_px / SOFT_RADIUS_PX) * visibility
}

pub fn smooth_unit(value: f32) -> f32 {
    let value = value.clamp(0.0, 1.0);
    value * value * (3.0 - 2.0 * value)
}
