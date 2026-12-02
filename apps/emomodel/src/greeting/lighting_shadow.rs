use std::ops::Range;

use anyhow::{Result, ensure};
use glam::{Vec2, Vec3};

use crate::cutout::Cutout;
#[cfg(target_os = "trueos")]
use crate::mesh::Mesh;

const SIZE: usize = 192;
// A tight light volume covers the hair, face and upper neck of AvatarSample_B.
const HALF_EXTENT: f32 = 0.235;
const DEPTH_SPAN: f32 = 0.52;
const CENTER: f32 = SIZE as f32 * 0.5;

pub(super) struct Shadow {
    face_sources: Vec<usize>,
    hair_vertices: usize,
    triangles: Vec<[usize; 3]>,
    projected: Vec<Vec3>,
    depth: DepthMap,
    light: Option<LightView>,
}

#[derive(Clone, Copy)]
struct LightView {
    center: Vec3,
    direction: Vec3,
    horizontal: Vec3,
    vertical: Vec3,
}

impl LightView {
    fn new(center: Vec3, direction: Vec3) -> Option<Self> {
        let direction = direction.try_normalize()?;
        let reference_up = if direction.y.abs() > 0.95 {
            Vec3::Z
        } else {
            Vec3::Y
        };
        let right = direction.cross(reference_up).try_normalize()?;
        let up = right.cross(direction);
        let scale = CENTER / HALF_EXTENT;
        Some(Self {
            center,
            direction,
            horizontal: right * scale,
            vertical: -up * scale,
        })
    }

    fn project(self, point: Vec3) -> Vec3 {
        let relative = point - self.center;
        Vec3::new(
            CENTER + relative.dot(self.horizontal),
            CENTER + relative.dot(self.vertical),
            0.5 - relative.dot(self.direction) / DEPTH_SPAN,
        )
    }
}

struct DepthMap {
    texels: Vec<f32>,
}

impl DepthMap {
    fn new() -> Self {
        Self {
            texels: vec![1.0; SIZE * SIZE],
        }
    }

    fn draw(&mut self, [a, b, c]: [Vec3; 3]) {
        let origin = a.truncate();
        let end = b.truncate();
        let tip = c.truncate();
        let ab = end - origin;
        let ac = tip - origin;
        let area = ab.perp_dot(ac);
        if !area.is_finite() || area.abs() < 1e-5 {
            return;
        }
        let half_pixel = Vec2::splat(0.5);
        let min = (origin.min(end).min(tip) - half_pixel)
            .ceil()
            .max(Vec2::ZERO);
        let max = (origin.max(end).max(tip) - half_pixel)
            .floor()
            .min(Vec2::splat((SIZE - 1) as f32));
        if min.x > max.x || min.y > max.y {
            return;
        }

        let inverse_area = area.recip();
        let weight_b = Vec2::new(ac.y, -ac.x) * inverse_area;
        let weight_c = Vec2::new(-ab.y, ab.x) * inverse_area;
        let depth_b = b.z - a.z;
        let depth_c = c.z - a.z;
        let first = min + half_pixel - origin;
        for (row, y) in (min.y as usize..=max.y as usize).enumerate() {
            let start = y * SIZE + min.x as usize;
            let end = y * SIZE + max.x as usize + 1;
            let offset = first + Vec2::new(0.0, row as f32);
            let mut u = offset.dot(weight_b);
            let mut v = offset.dot(weight_c);
            for depth in &mut self.texels[start..end] {
                // A tiny overlap at shared edges avoids cracks between coplanar triangles.
                if u >= -1e-5 && v >= -1e-5 && u + v <= 1.0 + 1e-5 {
                    let candidate = a.z + u * depth_b + v * depth_c;
                    if candidate >= 0.0 && candidate < *depth {
                        *depth = candidate;
                    }
                }
                u += weight_b.x;
                v += weight_c.x;
            }
        }
    }

    fn visibility(&self, light: LightView, position: Vec3, normal: Vec3) -> f32 {
        let projected = light.project(position);
        let x = projected.x;
        let y = projected.y;
        if !(0.0..SIZE as f32).contains(&x)
            || !(0.0..SIZE as f32).contains(&y)
            || !(0.0..1.0).contains(&projected.z)
        {
            return 1.0;
        }
        let facing = normal.dot(light.direction).clamp(0.0, 1.0);
        let bias = 0.006 + 0.013 * (1.0 - facing);
        let reference = projected.z - bias;
        let center = Vec2::new(x, y) - Vec2::splat(0.5);
        let compare = |x: i32, y: i32| {
            let x = x as usize;
            let y = y as usize;
            if x >= SIZE || y >= SIZE || reference <= self.texels[y * SIZE + x] {
                1.0
            } else {
                0.0
            }
        };
        let mut visibility = 0.0;
        for offset in [
            Vec2::new(-1.25, -1.25),
            Vec2::new(1.25, -1.25),
            Vec2::new(-1.25, 1.25),
            Vec2::new(1.25, 1.25),
        ] {
            let point = center + offset;
            let grid = point.floor();
            let weights = point - grid;
            let x = grid.x as i32;
            let y = grid.y as i32;
            let top = compare(x, y) * (1.0 - weights.x) + compare(x + 1, y) * weights.x;
            let bottom = compare(x, y + 1) * (1.0 - weights.x) + compare(x + 1, y + 1) * weights.x;
            visibility += top * (1.0 - weights.y) + bottom * weights.y;
        }
        visibility * 0.25
    }
}

impl Shadow {
    #[cfg(target_os = "trueos")]
    pub(super) fn new(mesh: &Mesh, hair_cutout: &Cutout) -> Result<Self> {
        let indices = mesh.indices.as_chunks::<3>().0;
        let sections = &mesh.material_triangles;
        Self::from_sections(
            mesh.material_vertices[0].clone(),
            mesh.material_vertices[2].clone(),
            &indices[sections[0].clone()],
            &indices[sections[2].clone()],
            hair_cutout,
        )
    }

    fn from_sections(
        face: Range<usize>,
        hair: Range<usize>,
        face_triangles: &[[u32; 3]],
        hair_triangles: &[[u32; 3]],
        hair_cutout: &Cutout,
    ) -> Result<Self> {
        let (cutout_triangles, tail) = hair_cutout.indices().as_chunks::<3>();
        ensure!(tail.is_empty(), "invalid shadow cutout triangles");
        let mut triangles = Vec::with_capacity(
            face_triangles.len() + hair_triangles.len() + cutout_triangles.len(),
        );
        let mut face_sources = Vec::new();
        let mut face_remap = vec![None; face.len()];
        for triangle in face_triangles {
            let mut remapped = [0; 3];
            for (output, &index) in remapped.iter_mut().zip(triangle) {
                let index = index as usize;
                ensure!(
                    face.contains(&index),
                    "shadow caster outside the face section"
                );
                *output = *face_remap[index - face.start].get_or_insert_with(|| {
                    let compact = face_sources.len();
                    face_sources.push(index);
                    compact
                });
            }
            triangles.push(remapped);
        }
        for triangle in hair_triangles {
            let triangle = triangle.map(|index| index as usize);
            ensure!(
                triangle.iter().all(|index| hair.contains(index)),
                "shadow caster outside the hair section"
            );
            triangles.push(triangle.map(|index| face_sources.len() + index - hair.start));
        }
        let cutout_base = face_sources.len() + hair.len();
        triangles.extend(
            cutout_triangles
                .iter()
                .map(|triangle| triangle.map(|index| cutout_base + index as usize)),
        );
        Ok(Self {
            face_sources,
            hair_vertices: hair.len(),
            triangles,
            projected: vec![Vec3::ZERO; cutout_base + hair_cutout.len()],
            depth: DepthMap::new(),
            light: None,
        })
    }

    pub(super) fn prepare(
        &mut self,
        head_anchor: Vec3,
        light_direction: Vec3,
        position_at: impl Fn(usize) -> [f32; 3],
        hair_position_at: impl Fn(usize) -> [f32; 3],
        hair_cutout: &Cutout,
    ) {
        self.light = LightView::new(head_anchor, light_direction);
        let Some(light) = self.light else { return };
        let (face, rest) = self.projected.split_at_mut(self.face_sources.len());
        let (hair, cutouts) = rest.split_at_mut(self.hair_vertices);
        for (vertex, &index) in face.iter_mut().zip(&self.face_sources) {
            *vertex = light.project(Vec3::from_array(position_at(index)));
        }
        for (index, vertex) in hair.iter_mut().enumerate() {
            *vertex = light.project(Vec3::from_array(hair_position_at(index)));
        }
        // The orthographic projection is affine, so the cutout can interpolate projected vertices.
        for (vertex, point) in cutouts
            .iter_mut()
            .zip(hair_cutout.interpolate(|index| hair[index]))
        {
            *vertex = point;
        }
        self.depth.texels.fill(1.0);
        for &triangle in &self.triangles {
            self.depth.draw(triangle.map(|index| self.projected[index]));
        }
    }

    pub(super) fn visibility(&self, position: Vec3, normal: Vec3) -> f32 {
        self.light
            .map_or(1.0, |light| self.depth.visibility(light, position, normal))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nearest_depth_wins_across_winding_and_cropped_triangles() {
        let mut depth = DepthMap::new();
        let triangle = [
            Vec3::new(-10.0, -10.0, 0.6),
            Vec3::new(10.0, -10.0, 0.6),
            Vec3::new(10.0, 10.0, 0.6),
        ];
        depth.draw(triangle);
        let [a, b, c] = triangle.map(|v| Vec3::new(v.x, v.y, 0.2));
        depth.draw([c, b, a]);
        depth.draw(triangle);
        assert_eq!(depth.texels[3], 0.2);
        assert_eq!(depth.texels[3 * SIZE], 1.0);
    }

    #[test]
    fn visibility_filters_edges_and_keeps_self_shadow_bias() {
        let mut depth = DepthMap::new();
        for row in depth.texels.chunks_exact_mut(SIZE) {
            row[..SIZE / 2].fill(0.25);
        }
        let light = LightView::new(Vec3::ZERO, Vec3::Z).unwrap();
        assert_eq!(depth.visibility(light, Vec3::X * 0.1, Vec3::Z), 0.0);
        assert_eq!(depth.visibility(light, -Vec3::X * 0.1, Vec3::Z), 1.0);
        assert_eq!(depth.visibility(light, Vec3::ZERO, Vec3::Z), 0.5);
        let caster = Vec3::new(0.1, 0.0, DEPTH_SPAN * 0.25);
        assert_eq!(depth.visibility(light, caster, Vec3::Z), 1.0);
        assert_eq!(depth.visibility(light, Vec3::X, Vec3::Z), 1.0);
    }

    #[test]
    fn posed_cutout_shadow_tracks_a_moving_light() {
        let mut bytes = vec![3, 0, 0, 0, 3, 0, 0, 0];
        for [u, v] in [[1.0f32, 0.0], [0.0, 1.0], [0.1, 0.1]] {
            for corner in [0u32, 1, 2] {
                bytes.extend(corner.to_le_bytes());
            }
            for value in [u, v, 0.0, 0.0] {
                bytes.extend(value.to_le_bytes());
            }
        }
        for corner in [0u32, 1, 2] {
            bytes.extend(corner.to_le_bytes());
        }
        let cutout = Cutout::read(&bytes, [[0, 1, 2]].into_iter(), 0).unwrap();
        let mut shadow = Shadow::from_sections(0..3, 3..6, &[[0, 1, 2]], &[], &cutout).unwrap();
        let face = [[-0.18, -0.18, 0.0], [0.18, -0.18, 0.0], [0.0, 0.18, 0.0]];
        let hair = [
            [-0.03, -0.05, 0.12],
            [0.03, -0.05, 0.12],
            [0.0, 0.045, 0.12],
        ];
        let center = Vec3::ZERO;
        let moved = Vec3::new(-0.072, 0.0, 0.0);

        shadow.prepare(center, Vec3::Z, |i| face[i], |i| hair[i], &cutout);
        assert!(shadow.visibility(center, Vec3::Z) < 0.1);
        assert!(shadow.visibility(moved, Vec3::Z) > 0.9);

        shadow.prepare(
            center,
            Vec3::new(0.6, 0.0, 1.0),
            |i| face[i],
            |i| hair[i],
            &cutout,
        );
        assert!(shadow.visibility(center, Vec3::Z) > 0.9);
        assert!(shadow.visibility(moved, Vec3::Z) < 0.1);
    }
}
