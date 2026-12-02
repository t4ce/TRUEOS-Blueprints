use anyhow::{Context, Result, ensure};
use glam::Vec3;

const BACK_HAIR_ANCHOR: &[u8] = include_bytes!("../assets/back-hair-anchor-surface.glb");

pub(crate) fn back_hair_roots(include_extra: bool) -> Result<(Vec<Vec3>, usize)> {
    let AnchorSurface {
        mut positions,
        triangles,
    } = AnchorSurface::load()?;
    let base_count = positions.len();
    if include_extra {
        extend_roots(&mut positions, &triangles, base_count / 2);
        ensure!(
            positions.len() == base_count + base_count / 2,
            "back-hair anchor surface could not fit the extra guides"
        );
    }
    Ok((positions, base_count))
}

pub(crate) struct AnchorSurface {
    positions: Vec<Vec3>,
    triangles: Vec<[u32; 3]>,
}

impl AnchorSurface {
    pub(crate) fn load() -> Result<Self> {
        let asset =
            gltf::Gltf::from_slice(BACK_HAIR_ANCHOR).context("parse back-hair anchor surface")?;
        let blob = asset
            .blob
            .as_deref()
            .context("back-hair anchor has no embedded buffer")?;
        let primitive = asset
            .meshes()
            .find(|mesh| mesh.name() == Some("Back Hair AnkorSurf"))
            .and_then(|mesh| mesh.primitives().next())
            .context("missing Back Hair AnkorSurf mesh")?;
        let reader = primitive.reader(|_| Some(blob));
        let positions: Vec<_> = reader
            .read_positions()
            .context("back-hair anchor is missing positions")?
            .map(Vec3::from_array)
            .collect();
        ensure!(
            !positions.is_empty() && positions.iter().all(|position| position.is_finite()),
            "invalid back-hair anchor vertices"
        );
        ensure!(
            primitive.mode() == gltf::mesh::Mode::Triangles,
            "expected triangles in the back-hair anchor surface"
        );
        let indices: Vec<_> = reader
            .read_indices()
            .context("back-hair anchor is missing triangle indices")?
            .into_u32()
            .collect();
        let triangles =
            checked_triangles(&indices, positions.len()).context("back-hair anchor surface")?;
        ensure!(
            !triangles.is_empty(),
            "back-hair anchor surface has no triangles"
        );
        Ok(Self {
            positions,
            triangles: triangles.to_vec(),
        })
    }

    pub(crate) fn closest_point(&self, point: Vec3) -> Vec3 {
        self.triangles
            .iter()
            .map(|triangle| {
                closest_on_triangle(point, triangle.map(|index| self.positions[index as usize]))
            })
            .min_by(|a, b| {
                a.distance_squared(point)
                    .total_cmp(&b.distance_squared(point))
            })
            .expect("anchor surface has triangles")
    }
}

fn closest_on_triangle(point: Vec3, [a, b, c]: [Vec3; 3]) -> Vec3 {
    let ab = b - a;
    let ac = c - a;
    let normal = ab.cross(ac);
    let area_squared = normal.length_squared();
    let offset = point - a;
    let u = offset.cross(ac).dot(normal);
    let v = ab.cross(offset).dot(normal);
    if area_squared > 0.0 && u >= 0.0 && v >= 0.0 && u + v <= area_squared {
        return a + ab * (u / area_squared) + ac * (v / area_squared);
    }

    [(a, b), (b, c), (c, a)]
        .into_iter()
        .map(|(start, end)| {
            let edge = end - start;
            let t = (point - start).dot(edge) / edge.length_squared().max(f32::MIN_POSITIVE);
            start + edge * t.clamp(0.0, 1.0)
        })
        .min_by(|a, b| {
            a.distance_squared(point)
                .total_cmp(&b.distance_squared(point))
        })
        .unwrap()
}

pub(crate) fn checked_triangles(indices: &[u32], vertices: usize) -> Result<&[[u32; 3]]> {
    let (triangles, extra) = indices.as_chunks::<3>();
    ensure!(
        extra.is_empty() && indices.iter().all(|&index| (index as usize) < vertices),
        "invalid triangle indices"
    );
    Ok(triangles)
}

#[cfg(test)]
pub(crate) fn reference_roots() -> Vec<Vec3> {
    back_hair_roots(false).unwrap().0
}

pub(crate) fn extend_roots(roots: &mut Vec<Vec3>, triangles: &[[u32; 3]], extra: usize) {
    if extra == 0 {
        return;
    }

    let mut total_area = 0.0;
    let surface: Vec<_> = triangles
        .iter()
        .filter_map(|triangle| {
            let [a, b, c] = triangle.map(|index| roots[index as usize]);
            let area = (b - a).cross(c - a).length() * 0.5;
            if area > 0.0 {
                total_area += area;
                Some(([a, b, c], total_area))
            } else {
                None
            }
        })
        .collect();
    if surface.is_empty() {
        return;
    }

    // Sample by surface area, then add candidates in furthest-first order so
    // every budget prefix fills the remaining gaps between the authored roots.
    let sample_count = (32 * extra).max(512);
    let mut candidates = Vec::with_capacity(sample_count);
    let mut triangle = 0;
    for sample in 0..sample_count {
        let area = total_area * ((sample as f32 + 0.5) / sample_count as f32);
        while surface[triangle].1 < area {
            triangle += 1;
        }
        let [a, b, c] = surface[triangle].0;
        let radius = radical_inverse(sample + 1, 2).sqrt();
        let across = radical_inverse(sample + 1, 3);
        let point = a * (1.0 - radius) + b * (radius * (1.0 - across)) + c * (radius * across);
        let distance = roots
            .iter()
            .map(|root| root.distance_squared(point))
            .fold(f32::INFINITY, f32::min);
        candidates.push((point, distance));
    }

    for _ in 0..extra {
        let Some((index, _)) = candidates
            .iter()
            .enumerate()
            .max_by(|(_, a), (_, b)| a.1.total_cmp(&b.1))
        else {
            break;
        };
        let (root, distance) = candidates.swap_remove(index);
        if distance <= 1e-12 {
            break;
        }
        roots.push(root);
        for (point, nearest) in &mut candidates {
            *nearest = nearest.min(point.distance_squared(root));
        }
    }
}

fn radical_inverse(mut index: usize, base: usize) -> f32 {
    let step = 1.0 / base as f32;
    let mut factor = step;
    let mut value = 0.0;
    while index > 0 {
        value += (index % base) as f32 * factor;
        index /= base;
        factor *= step;
    }
    value
}
