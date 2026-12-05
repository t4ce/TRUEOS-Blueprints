use anyhow::{Context, Result, ensure};
use glam::{DVec3, Vec3};
use std::ops::Range;

use crate::autobs::{ARC_LIMIT, BASE_YAW, CAMERA_PITCH, camera_back, view_back};

pub(super) const HAIR_MATERIAL: &str = "N00_000_Hair_00_HAIR_01 (Instance)";
pub(super) const BODY_MATERIAL: &str = "N00_000_00_Body_00_SKIN (Instance)";
pub(super) const FACE_MATERIAL: &str = "N00_000_00_Face_00_SKIN (Instance)";
pub(super) const MOUTH_MATERIAL: &str = "N00_000_00_FaceMouth_00_FACE (Instance)";
#[cfg(any(target_os = "trueos", test))]
const MOUTH_TRIANGLES: usize = 1_696;
#[cfg(any(target_os = "trueos", test))]
const EYE_WHITE_TRIANGLES: usize = 528;
#[cfg(any(target_os = "trueos", test))]
const MOUTH_PARTS: &[u8; MOUTH_TRIANGLES] =
    include_bytes!("../assets/AvatarSample_B-mouth-parts.bin");
#[cfg(any(target_os = "trueos", test))]
const MOUTH_INTERIOR: u8 = 0;
#[cfg(any(target_os = "trueos", test))]
const MOUTH_TEETH: u8 = 1;
#[cfg(any(target_os = "trueos", test))]
const MOUTH_TONGUE: u8 = 2;
#[cfg(any(target_os = "trueos", test))]
const MOUTH_OMIT: u8 = 3;
pub(super) const PREVIEW_MATERIALS: [&str; 3] = [FACE_MATERIAL, BODY_MATERIAL, HAIR_MATERIAL];
const FRAME_FILL: f32 = 0.86;
#[cfg(any(target_os = "trueos", test))]
const BACK_HAIR_SKIN: &[u8] = include_bytes!("../assets/AvatarSample_B-back-hair-skin.bin");
#[cfg(any(target_os = "trueos", test))]
const BACK_HAIR_FACE: &[u8] = include_bytes!("../assets/AvatarSample_B-back-hair-face.bin");
#[cfg(any(target_os = "trueos", test))]
pub(super) const AUTHORED_FACE_TRIANGLES: usize = 3_488;
pub(super) const LEGACY_FACE_VERTICES: usize = 4_171;
pub(super) const AUTHORED_FACE_VERTICES: usize = LEGACY_FACE_VERTICES + 42;
const BODY_TRIANGLES_BEFORE_TOENAILS: usize = 10_024;
#[cfg(any(target_os = "trueos", test))]
const AUTHORED_BODY_TRIANGLES: usize =
    BODY_TRIANGLES_BEFORE_TOENAILS + TOENAIL_COUNT * WHITE_NAIL_FAN_TRIANGLES;
#[cfg(any(target_os = "trueos", test))]
pub(super) const FINGERNAIL_COUNT: usize = 10;
const TOENAIL_COUNT: usize = 10;
#[cfg(any(target_os = "trueos", test))]
const WHITE_NAIL_COUNT: usize = FINGERNAIL_COUNT + TOENAIL_COUNT;
const WHITE_NAIL_FAN_TRIANGLES: usize = 24;
#[cfg(any(target_os = "trueos", test))]
pub(super) const WHITE_NAIL_TRIANGLES: usize = WHITE_NAIL_COUNT * WHITE_NAIL_FAN_TRIANGLES;
pub(super) const NAIL_OUTLINE_VERTICES: usize = WHITE_NAIL_FAN_TRIANGLES + 1;
pub(super) const LEGACY_BODY_VERTICES: usize = 8_535;
pub(super) const BODY_VERTICES_WITH_TOENAILS: usize =
    LEGACY_BODY_VERTICES + TOENAIL_COUNT * NAIL_OUTLINE_VERTICES;
pub(super) const BODY_VERTICES_BEFORE_TORSO: usize = BODY_VERTICES_WITH_TOENAILS + 34;
pub(super) const BODY_VERTICES_BEFORE_NECK: usize = BODY_VERTICES_BEFORE_TORSO + 46;
pub(super) const AUTHORED_BODY_VERTICES: usize = BODY_VERTICES_BEFORE_NECK + 54;
#[cfg(any(target_os = "trueos", test))]
const _: () = assert!(BACK_HAIR_SKIN.len() == BODY_TRIANGLES_BEFORE_TOENAILS.div_ceil(8));
#[cfg(any(target_os = "trueos", test))]
const _: () = assert!(BACK_HAIR_FACE.len() == AUTHORED_FACE_TRIANGLES.div_ceil(8));

pub(super) fn body_contact_index_count(glb: &[u8]) -> usize {
    if glb == crate::HUMANOID_GLB {
        // The toe fans shade the nails and do not change where the soles plant.
        BODY_TRIANGLES_BEFORE_TOENAILS * 3
    } else {
        usize::MAX
    }
}

#[cfg(any(target_os = "trueos", test))]
fn in_triangle_mask(index: usize, start: Option<usize>, count: usize, mask: &[u8]) -> bool {
    start
        .and_then(|start| index.checked_sub(start))
        .filter(|&offset| offset < count)
        .is_some_and(|offset| mask[offset / 8] & (1 << (offset % 8)) != 0)
}

#[cfg(any(target_os = "trueos", test))]
#[derive(Clone, Copy, PartialEq, Eq)]
enum CompactMaterial {
    Base,
    BackHairSkin,
    WhiteNail,
}

#[cfg(any(target_os = "trueos", test))]
pub(super) fn white_nail_rim_step(span_pixels: f32) -> usize {
    if span_pixels <= 6.0 {
        4
    } else if span_pixels <= 18.0 {
        2
    } else {
        1
    }
}

pub(super) const HAIR_ACCESSORY_TRIANGLES: usize = 241;

pub(super) fn is_hair_accessory_triangle(index: usize) -> bool {
    // The preserved accessory triangles precede the curls and editable short hair.
    index < HAIR_ACCESSORY_TRIANGLES
}

pub(super) struct Mesh {
    vertices: Vec<[f32; 3]>,
    reference_extent: (u32, u32),
    #[cfg(target_os = "trueos")]
    pub pixels_per_unit: f32,
    #[cfg(target_os = "trueos")]
    pub material_vertices: Vec<Range<usize>>,
    #[cfg(target_os = "trueos")]
    pub material_triangles: Vec<Range<usize>>,
    #[cfg(target_os = "trueos")]
    pub skin_triangle_count: usize,
    #[cfg(any(target_os = "trueos", test))]
    pub mouth_teeth: Vec<usize>,
    #[cfg(any(target_os = "trueos", test))]
    pub mouth_tongue: Vec<usize>,
    #[cfg(any(target_os = "trueos", test))]
    authored_face_start: Option<usize>,
    #[cfg(any(target_os = "trueos", test))]
    authored_body_start: Option<usize>,
    pub indices: Vec<u32>,
    double_sided: Vec<bool>,
    pub triangle_count: usize,
    pub hair_triangle_count: usize,
}

impl Mesh {
    pub fn vertex_count(&self) -> usize {
        self.vertices.len()
    }

    #[cfg(any(target_os = "trueos", test))]
    pub(super) fn is_back_hair_skin_triangle(&self, index: usize) -> bool {
        in_triangle_mask(
            index,
            self.authored_face_start,
            AUTHORED_FACE_TRIANGLES,
            BACK_HAIR_FACE,
        ) || in_triangle_mask(
            index,
            self.authored_body_start,
            BODY_TRIANGLES_BEFORE_TOENAILS,
            BACK_HAIR_SKIN,
        )
    }

    #[cfg(any(target_os = "trueos", test))]
    pub(super) fn white_nail_triangles(&self) -> Range<usize> {
        self.authored_body_start.map_or(0..0, |start| {
            // The authored nails fill the tail of the body primitive, with
            // their independent fans in authoring order.
            let end = start + AUTHORED_BODY_TRIANGLES;
            end - WHITE_NAIL_TRIANGLES..end
        })
    }

    #[cfg(any(target_os = "trueos", test))]
    pub(super) fn white_nail_outlines(&self) -> Result<Vec<[usize; NAIL_OUTLINE_VERTICES]>> {
        let triangles = self
            .indices
            .as_chunks::<3>()
            .0
            .get(self.white_nail_triangles())
            .context("invalid white nail triangle range")?;
        let mut outlines = Vec::with_capacity(triangles.len() / WHITE_NAIL_FAN_TRIANGLES);
        for triangles in triangles.chunks_exact(WHITE_NAIL_FAN_TRIANGLES) {
            let [center, first, _] = triangles[0].map(|index| index as usize);
            let mut outline = [0; NAIL_OUTLINE_VERTICES];
            outline[0] = center;
            let mut next = first;
            for (index, &triangle) in triangles.iter().enumerate() {
                let [fan, rim, following] = triangle.map(|index| index as usize);
                ensure!(
                    fan == center && rim == next && !outline[..=index].contains(&rim),
                    "white nail triangles are not one ordered fan"
                );
                outline[index + 1] = rim;
                next = following;
            }
            ensure!(
                next == first && outline.iter().all(|&index| index < self.vertex_count()),
                "white nail outline is not a closed fan of source vertices"
            );
            ensure!(
                outlines
                    .iter()
                    .flatten()
                    .all(|index| !outline.contains(index)),
                "white nail fans share a source vertex"
            );
            outlines.push(outline);
        }
        Ok(outlines)
    }

    #[cfg(target_os = "trueos")]
    pub(super) fn uses_authored_skin_material(&self, index: usize) -> bool {
        self.is_back_hair_skin_triangle(index) || self.white_nail_triangles().contains(&index)
    }

    #[cfg(any(target_os = "trueos", test))]
    pub(super) fn compact_vertices(
        &self,
        split_back_hair_skin: bool,
    ) -> (Vec<usize>, Vec<u32>, [usize; 2]) {
        let mut mapping = vec![u32::MAX; self.vertex_count()];
        let mut sources = Vec::new();
        let mut indices = vec![0; self.indices.len()];
        let mut starts = [0; 2];
        let nail_triangles = self.white_nail_triangles();
        let groups = [
            CompactMaterial::Base,
            CompactMaterial::BackHairSkin,
            CompactMaterial::WhiteNail,
        ];
        for (group, material) in groups.into_iter().enumerate() {
            if group > 0 {
                starts[group - 1] = sources.len();
                // The material edge can share a position and normal with skin.
                // Give those vertices one UV for each material.
                mapping.fill(u32::MAX);
            }
            if material == CompactMaterial::BackHairSkin && !split_back_hair_skin {
                continue;
            }
            for (triangle, (source, destination)) in self
                .indices
                .as_chunks::<3>()
                .0
                .iter()
                .zip(indices.as_chunks_mut::<3>().0)
                .enumerate()
            {
                let triangle_material = if nail_triangles.contains(&triangle) {
                    CompactMaterial::WhiteNail
                } else if split_back_hair_skin && self.is_back_hair_skin_triangle(triangle) {
                    CompactMaterial::BackHairSkin
                } else {
                    CompactMaterial::Base
                };
                if triangle_material != material {
                    continue;
                }
                *destination = source.map(|index| {
                    let index = index as usize;
                    let slot = &mut mapping[index];
                    if *slot == u32::MAX {
                        *slot = sources.len() as u32;
                        sources.push(index);
                    }
                    *slot
                });
            }
        }
        (sources, indices, starts)
    }

    pub fn projected_vertices(
        &self,
        width: u32,
        height: u32,
    ) -> impl Iterator<Item = [f32; 3]> + '_ {
        // Keep the original pixel offsets from the center as the viewport changes.
        let (reference_width, reference_height) = self.reference_extent;
        let x_scale = reference_width as f32 / width as f32;
        let y_scale = reference_height as f32 / height as f32;
        self.vertices
            .iter()
            .map(move |&[x, y, z]| [x * x_scale, y * y_scale, z])
    }

    pub fn retained_triangles<'a>(
        &'a self,
        compact_indices: &'a [u32],
        positions: &'a [[f32; 3]],
        section: Range<usize>,
    ) -> impl Iterator<Item = [u32; 3]> + 'a {
        debug_assert_eq!(compact_indices.len(), self.indices.len());
        let center = view_back(BASE_YAW).as_dvec3();
        let horizontal = camera_back(BASE_YAW).as_dvec3() * f64::from(CAMERA_PITCH.cos());
        let side_margin = DVec3::Y.cross(horizontal) * f64::from(ARC_LIMIT.sin());
        let depth_margin = horizontal * f64::from(1.0 - ARC_LIMIT.cos());
        compact_indices.as_chunks::<3>().0[section.clone()]
            .iter()
            .zip(&self.double_sided[section])
            .flat_map(move |(&triangle, &double_sided)| {
                let (facing, reverse) = if double_sided {
                    camera_winding(triangle, positions, center, side_margin, depth_margin)
                } else {
                    (triangle, None)
                };
                std::iter::once(facing).chain(reverse)
            })
    }
}

fn camera_winding(
    triangle: [u32; 3],
    positions: &[[f32; 3]],
    center: DVec3,
    side_margin: DVec3,
    depth_margin: DVec3,
) -> ([u32; 3], Option<[u32; 3]>) {
    let [a, b, c] =
        triangle.map(|index| DVec3::from_array(positions[index as usize].map(f64::from)));
    let normal = (b - a).cross(c - a);
    let facing = normal.dot(center);
    let margin = normal.dot(side_margin).abs() + normal.dot(depth_margin).abs();
    let [a, b, c] = triangle;
    let reverse = [a, c, b];
    // Bound the change in facing across the pitched camera's yaw arc.
    if facing < -margin {
        (reverse, None)
    } else if facing >= margin {
        (triangle, None)
    } else {
        (triangle, Some(reverse))
    }
}

pub(super) fn prepare(glb: &[u8], width: u32, height: u32) -> Result<Mesh> {
    prepare_materials(glb, width, height, &PREVIEW_MATERIALS, false, &[])
}

pub(super) fn prepare_materials(
    glb: &[u8],
    width: u32,
    height: u32,
    materials: &[&str],
    separate_hair_accessories: bool,
    covered_hair_triangles: &[u32],
) -> Result<Mesh> {
    ensure!(width != 0 && height != 0, "empty preview extent");
    let asset = gltf::Gltf::from_slice(glb).context("parse humanoid GLB")?;
    let blob = asset
        .blob
        .as_deref()
        .context("humanoid GLB has no binary buffer")?;
    let mut vertices = Vec::new();
    #[cfg(target_os = "trueos")]
    let mut material_vertices = Vec::with_capacity(materials.len());
    #[cfg(target_os = "trueos")]
    let mut material_triangles = Vec::with_capacity(materials.len());
    let mut indices = Vec::new();
    let mut double_sided = Vec::new();
    #[cfg(any(target_os = "trueos", test))]
    let authored = glb == crate::HUMANOID_GLB;
    #[cfg(any(target_os = "trueos", test))]
    let mut authored_face_start = None;
    #[cfg(any(target_os = "trueos", test))]
    let mut authored_body_start = None;
    #[cfg(any(target_os = "trueos", test))]
    let mut mouth_teeth = Vec::new();
    #[cfg(any(target_os = "trueos", test))]
    let mut mouth_tongue = Vec::new();
    let mut skin_index_count = 0;
    let mut hair_triangle_count = 0;
    let back = camera_back(BASE_YAW);
    let right = Vec3::Y.cross(back);

    for &name in materials {
        let primitive = asset
            .meshes()
            .flat_map(|mesh| mesh.primitives())
            .find(|primitive| primitive.material().name() == Some(name))
            .with_context(|| format!("missing humanoid material {name}"))?;
        ensure!(
            primitive.mode() == gltf::mesh::Mode::Triangles,
            "expected skin triangles"
        );
        let reader = primitive
            .reader(|buffer| matches!(buffer.source(), gltf::buffer::Source::Bin).then_some(blob));
        let first_vertex = u32::try_from(vertices.len()).context("too many humanoid vertices")?;
        // The embedded rest skin transforms are identity. View the -Z front from 36 degrees.
        vertices.extend(
            reader
                .read_positions()
                .context("missing skin positions")?
                .map(|position| {
                    let position = Vec3::from_array(position);
                    [position.dot(right), position.y, position.dot(back)]
                }),
        );
        let vertex_count =
            u32::try_from(vertices.len()).context("too many humanoid vertices")? - first_vertex;
        #[cfg(target_os = "trueos")]
        material_vertices.push(first_vertex as usize..vertices.len());
        let start = indices.len();
        let source_indices = reader
            .read_indices()
            .context("missing skin indices")?
            .into_u32();
        #[cfg(any(target_os = "trueos", test))]
        let authored_mouth = authored && name == MOUTH_MATERIAL;
        #[cfg(any(target_os = "trueos", test))]
        let source_indices = {
            let count = if authored_mouth {
                // The two eye-white patches are the final triangles of this
                // primitive. Keep the shared vertex layout for skinning.
                ensure!(
                    source_indices.len() == (MOUTH_TRIANGLES + EYE_WHITE_TRIANGLES) * 3,
                    "unexpected authored mouth triangle layout"
                );
                MOUTH_TRIANGLES * 3
            } else {
                source_indices.len()
            };
            source_indices.take(count)
        };
        for (corner, index) in source_indices.enumerate() {
            ensure!(index < vertex_count, "skin index outside its vertex range");
            let triangle = corner / 3;
            let vertex = first_vertex + index;
            #[cfg(any(target_os = "trueos", test))]
            if authored_mouth {
                match MOUTH_PARTS[triangle] {
                    MOUTH_INTERIOR => (),
                    MOUTH_TEETH => mouth_teeth.push(vertex as usize),
                    MOUTH_TONGUE => mouth_tongue.push(vertex as usize),
                    MOUTH_OMIT => continue,
                    _ => anyhow::bail!("invalid authored mouth part for triangle {triangle}"),
                }
            }
            let replaced = name == HAIR_MATERIAL
                && ((separate_hair_accessories && is_hair_accessory_triangle(triangle))
                    || covered_hair_triangles
                        .binary_search(&(triangle as u32))
                        .is_ok());
            if !replaced {
                indices.push(vertex);
            }
        }
        let index_count = indices.len() - start;
        ensure!(
            index_count != 0 && index_count.is_multiple_of(3),
            "invalid skin index count"
        );
        #[cfg(target_os = "trueos")]
        material_triangles.push(start / 3..indices.len() / 3);
        #[cfg(any(target_os = "trueos", test))]
        if authored {
            let section = match name {
                FACE_MATERIAL => Some((&mut authored_face_start, AUTHORED_FACE_TRIANGLES)),
                BODY_MATERIAL => Some((&mut authored_body_start, AUTHORED_BODY_TRIANGLES)),
                _ => None,
            };
            if let Some((section_start, triangle_count)) = section {
                ensure!(
                    index_count / 3 == triangle_count,
                    "authored skin materials need the canonical triangle order for {name}"
                );
                *section_start = Some(start / 3);
            }
        }
        if name == HAIR_MATERIAL {
            hair_triangle_count = index_count / 3;
        } else if matches!(name, FACE_MATERIAL | BODY_MATERIAL) {
            skin_index_count = indices.len();
        }
        double_sided.extend(std::iter::repeat_n(
            primitive.material().double_sided(),
            index_count / 3,
        ));
    }

    // Frame the referenced skin vertices so hair does not change the rest view's fit.
    let mut minimum = Vec3::splat(f32::INFINITY);
    let mut maximum = Vec3::splat(f32::NEG_INFINITY);
    for &index in &indices[..skin_index_count] {
        let position = Vec3::from_array(vertices[index as usize]);
        minimum = minimum.min(position);
        maximum = maximum.max(position);
    }
    let span = maximum - minimum;
    ensure!(
        span.is_finite() && span.x > 0.0 && span.y > 0.0,
        "empty humanoid projection"
    );
    let reference_extent = (width, height);
    let (width, height) = (width as f32, height as f32);
    let scale = FRAME_FILL * (width / span.x).min(height / span.y);
    let center = (minimum + maximum) * 0.5;
    for [x, y, z] in &mut vertices {
        *x = (*x - center.x) * (2.0 * scale / width);
        *y = (*y - center.y) * (2.0 * scale / height);
        *z = 0.5;
        ensure!(
            x.is_finite() && y.is_finite(),
            "nonfinite humanoid position"
        );
    }
    let triangle_count = indices.len() / 3;
    #[cfg(any(target_os = "trueos", test))]
    for vertices in [&mut mouth_teeth, &mut mouth_tongue] {
        vertices.sort_unstable();
        vertices.dedup();
    }
    Ok(Mesh {
        indices,
        double_sided,
        vertices,
        reference_extent,
        #[cfg(target_os = "trueos")]
        pixels_per_unit: scale,
        #[cfg(target_os = "trueos")]
        material_vertices,
        #[cfg(target_os = "trueos")]
        material_triangles,
        #[cfg(target_os = "trueos")]
        skin_triangle_count: skin_index_count / 3,
        #[cfg(any(target_os = "trueos", test))]
        mouth_teeth,
        #[cfg(any(target_os = "trueos", test))]
        mouth_tongue,
        #[cfg(any(target_os = "trueos", test))]
        authored_face_start,
        #[cfg(any(target_os = "trueos", test))]
        authored_body_start,
        triangle_count,
        hair_triangle_count,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_mouth_draw_uses_the_authored_parts() {
        let glb = crate::HUMANOID_GLB;
        let asset = gltf::Gltf::from_slice(glb).unwrap();
        let mouth = asset
            .meshes()
            .flat_map(|mesh| mesh.primitives())
            .find(|part| part.material().name() == Some(MOUTH_MATERIAL))
            .unwrap();
        let reader = mouth.reader(|_| asset.blob.as_deref());
        let positions: Vec<_> = reader.read_positions().unwrap().collect();
        let indices: Vec<_> = reader.read_indices().unwrap().into_u32().collect();
        assert_eq!(indices.len(), (MOUTH_TRIANGLES + EYE_WHITE_TRIANGLES) * 3);
        let (oral, white) = indices.split_at(MOUTH_TRIANGLES * 3);
        assert!(
            oral.iter()
                .all(|&index| positions[index as usize][1] < 1.34)
        );
        assert!(
            white
                .iter()
                .all(|&index| positions[index as usize][1] > 1.34)
        );

        let mesh =
            prepare_materials(glb, 640, 560, &[FACE_MATERIAL, MOUTH_MATERIAL], false, &[]).unwrap();
        assert_eq!(mesh.triangle_count, AUTHORED_FACE_TRIANGLES + 1_472);
        let (drawn, _) = mesh.indices[AUTHORED_FACE_TRIANGLES * 3..].as_chunks::<3>();
        let mut drawn = drawn.iter();
        let mut counts = [0; 4];
        for (&triangle, &part) in oral.as_chunks::<3>().0.iter().zip(MOUTH_PARTS) {
            let triangle = triangle.map(|index| index + positions.len() as u32);
            counts[usize::from(part)] += 1;
            if part != MOUTH_OMIT {
                assert_eq!(drawn.next(), Some(&triangle));
            }
            for index in triangle.map(|index| index as usize) {
                assert_eq!(
                    mesh.mouth_teeth.binary_search(&index).is_ok(),
                    part == MOUTH_TEETH
                );
                assert_eq!(
                    mesh.mouth_tongue.binary_search(&index).is_ok(),
                    part == MOUTH_TONGUE
                );
            }
        }
        assert!(drawn.next().is_none());
        assert_eq!(counts, [480, 768, 224, 224]);
    }

    #[test]
    fn compact_skin_groups_split_back_hair_skin_and_keep_nails_separate() {
        let mut mesh =
            prepare_materials(crate::HUMANOID_GLB, 640, 560, &PREVIEW_MATERIALS, true, &[])
                .unwrap();
        let (ordinary_sources, ordinary_indices, [ordinary_back_skin, ordinary_nail]) =
            mesh.compact_vertices(false);
        let (sources, indices, [back_skin_start, nail_start]) = mesh.compact_vertices(true);
        assert_eq!(sources.len() - ordinary_sources.len(), 64);
        assert_eq!(nail_start - back_skin_start, 618);
        assert_eq!(
            sources.len() - nail_start,
            WHITE_NAIL_COUNT * NAIL_OUTLINE_VERTICES
        );
        assert_eq!(ordinary_back_skin, ordinary_nail);
        let nails = mesh.white_nail_triangles();
        assert_eq!(nails.len(), WHITE_NAIL_TRIANGLES);
        assert_eq!(nails.end, AUTHORED_FACE_TRIANGLES + AUTHORED_BODY_TRIANGLES);
        let outlines = mesh.white_nail_outlines().unwrap();
        assert_eq!(outlines.len(), WHITE_NAIL_COUNT);
        let outline_sources: Vec<_> = outlines.iter().flatten().copied().collect();
        assert_eq!(outline_sources, sources[nail_start..]);
        assert_eq!(outline_sources, ordinary_sources[ordinary_nail..]);
        assert_eq!(
            outline_sources
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len(),
            WHITE_NAIL_COUNT * NAIL_OUTLINE_VERTICES
        );
        for (triangles, [center, rim @ ..]) in mesh.indices.as_chunks::<3>().0[nails.clone()]
            .chunks_exact(WHITE_NAIL_FAN_TRIANGLES)
            .zip(&outlines)
        {
            for (triangle, (&rim, &following)) in triangles
                .iter()
                .zip(rim.iter().zip(rim.iter().cycle().skip(1)))
            {
                assert_eq!(
                    *triangle,
                    [*center, rim, following].map(|index| index as u32)
                );
            }
        }
        for triangle in ordinary_indices.as_chunks::<3>().0[nails.clone()].iter() {
            assert!(
                triangle
                    .iter()
                    .all(|&index| index as usize >= ordinary_nail)
            );
        }

        let mut back_skin_triangles = [0, 0];
        for (triangle, (original, compact)) in mesh
            .indices
            .as_chunks::<3>()
            .0
            .iter()
            .zip(indices.as_chunks::<3>().0)
            .enumerate()
        {
            let back_skin = mesh.is_back_hair_skin_triangle(triangle);
            if back_skin {
                assert!(triangle < nails.start);
                back_skin_triangles[usize::from(triangle >= AUTHORED_FACE_TRIANGLES)] += 1;
            }
            assert_eq!(
                compact.map(|index| sources[index as usize] as u32),
                *original
            );
            assert!(compact.iter().all(|&index| {
                (back_skin_start..nail_start).contains(&(index as usize)) == back_skin
                    && (index as usize >= nail_start) == nails.contains(&triangle)
            }));
        }
        assert_eq!(back_skin_triangles, [168, 908]);

        // A shared boundary index between the two fans must fail validation.
        let first_fan_end = (nails.start + WHITE_NAIL_FAN_TRIANGLES) * 3;
        mesh.indices[first_fan_end - 1] = outlines[1][1] as u32;
        assert!(mesh.white_nail_outlines().is_err());
    }

    #[test]
    fn white_nail_rim_uses_nested_steps_at_pixel_coverage_boundaries() {
        assert_eq!(white_nail_rim_step(0.0), 4);
        assert_eq!(white_nail_rim_step(6.0), 4);
        assert_eq!(white_nail_rim_step(6.01), 2);
        assert_eq!(white_nail_rim_step(18.0), 2);
        assert_eq!(white_nail_rim_step(18.01), 1);
    }

    #[test]
    fn animated_mesh_reserves_hair_accessories_for_their_cutouts() {
        let glb = crate::HUMANOID_GLB;
        let reference = prepare(glb, 640, 560).unwrap();
        let procedural = prepare_materials(glb, 640, 560, &PREVIEW_MATERIALS, true, &[]).unwrap();
        assert_eq!(procedural.vertices, reference.vertices);
        assert_eq!(
            procedural.hair_triangle_count,
            reference.hair_triangle_count - HAIR_ACCESSORY_TRIANGLES
        );
        let hair_start = reference.triangle_count - reference.hair_triangle_count;
        let triangles = reference.indices.as_chunks::<3>().0;
        let expected = triangles[..hair_start]
            .iter()
            .chain(&triangles[hair_start + HAIR_ACCESSORY_TRIANGLES..]);
        assert!(procedural.indices.as_chunks::<3>().0.iter().eq(expected));
    }

    #[test]
    fn body_winding_and_double_sided_coverage_survive_the_observer_arc() {
        let glb = include_bytes!("../assets/AvatarSample_B.glb");
        let asset = gltf::Gltf::from_slice(glb).unwrap();
        let mut source_indices = Vec::new();
        let mut positions = Vec::new();
        let hair_vertex_start = AUTHORED_FACE_VERTICES + AUTHORED_BODY_VERTICES;
        for (material, first_vertex) in PREVIEW_MATERIALS.into_iter().zip([
            0,
            AUTHORED_FACE_VERTICES as u32,
            hair_vertex_start as u32,
        ]) {
            let primitive = asset
                .meshes()
                .flat_map(|mesh| mesh.primitives())
                .find(|primitive| primitive.material().name() == Some(material))
                .unwrap();
            let reader = primitive.reader(|_| asset.blob.as_deref());
            positions.extend(reader.read_positions().unwrap());
            source_indices.extend(
                reader
                    .read_indices()
                    .unwrap()
                    .into_u32()
                    .map(|index| first_vertex + index),
            );
        }
        let source_triangles = source_indices.as_chunks::<3>().0;
        let (face, body_and_hair) = source_triangles.split_at(AUTHORED_FACE_TRIANGLES);
        let (body, hair) = body_and_hair.split_at(AUTHORED_BODY_TRIANGLES);
        assert_eq!(hair.len(), 2_120);
        let mesh = prepare(glb, 640, 560).unwrap();
        assert_eq!(mesh.vertex_count(), hair_vertex_start + 2_123);
        assert_eq!(mesh.triangle_count, face.len() + body.len() + hair.len());
        assert_eq!(mesh.hair_triangle_count, hair.len());
        assert_eq!(mesh.indices, source_indices);
        let body_start = face.len();
        let hair_start = body_start + body.len();
        let retained_body =
            mesh.retained_triangles(&mesh.indices, &positions, body_start..hair_start);
        assert!(retained_body.eq(body.iter().copied()));
        let retained_hair =
            mesh.retained_triangles(&mesh.indices, &positions, hair_start..mesh.triangle_count);
        assert!(
            retained_hair
                .flatten()
                .all(|index| index as usize >= hair_vertex_start)
        );
        let retained: Vec<_> = mesh
            .retained_triangles(&mesh.indices, &positions, 0..mesh.triangle_count)
            .collect();
        assert!(retained.len() > mesh.triangle_count);
        assert!(retained.len() < mesh.triangle_count + face.len() + hair.len());
        for step in 0..=8 {
            let yaw = BASE_YAW + ARC_LIMIT * (step as f32 / 4.0 - 1.0);
            let back = view_back(yaw).as_dvec3();
            let facing = |triangle: [u32; 3]| {
                let [a, b, c] = triangle
                    .map(|index| DVec3::from_array(positions[index as usize].map(f64::from)));
                (b - a).cross(c - a).dot(back)
            };
            let expected = source_triangles.iter().enumerate().filter_map(|(i, &t)| {
                if facing(t) > 0.0 {
                    Some(t)
                } else if (i < face.len() || i >= face.len() + body.len()) && facing(t) < 0.0 {
                    Some([t[0], t[2], t[1]])
                } else {
                    None
                }
            });
            assert!(
                retained
                    .iter()
                    .copied()
                    .filter(|&t| facing(t) > 0.0)
                    .eq(expected)
            );
        }
    }

    #[test]
    fn adding_hair_keeps_the_body_fit() {
        let frame_aspect = |width, height| {
            let mesh = prepare(crate::HUMANOID_GLB, width, height).unwrap();
            let mut bound_x = 0.0_f32;
            let mut bound_y = 0.0_f32;
            let skin_indices = (mesh.triangle_count - mesh.hair_triangle_count) * 3;
            let (skin, hair) = mesh.indices.split_at(skin_indices);
            for &index in skin {
                let [x, y, z] = mesh.vertices[index as usize];
                assert_eq!(z, 0.5);
                bound_x = bound_x.max(x.abs());
                bound_y = bound_y.max(y.abs());
            }
            assert!((bound_x.max(bound_y) - FRAME_FILL).abs() < 0.000_01);
            assert!(hair.iter().all(|&index| {
                let [x, y, _] = mesh.vertices[index as usize];
                x.abs() <= 1.0 && y.abs() <= 1.0
            }));
            bound_x * width as f32 / (bound_y * height as f32)
        };
        assert!((frame_aspect(640, 560) - frame_aspect(240, 560)).abs() < 0.000_01);
    }

    #[test]
    fn resizing_keeps_the_avatar_centered_at_its_initial_pixel_size() {
        let mesh = prepare(include_bytes!("../assets/AvatarSample_B.glb"), 640, 560).unwrap();
        let pixel_positions = |width, height| {
            mesh.projected_vertices(width, height)
                .map(move |[x, y, z]| [x * width as f32 * 0.5, y * height as f32 * 0.5, z])
        };
        let initial: Vec<_> = pixel_positions(640, 560).collect();
        for (width, height) in [(1920, 1080), (240, 560), (640, 160), (640, 560)] {
            for ([x, y, z], &[initial_x, initial_y, initial_z]) in
                pixel_positions(width, height).zip(&initial)
            {
                assert!((x - initial_x).abs() < 0.000_1);
                assert!((y - initial_y).abs() < 0.000_1);
                assert_eq!(z, initial_z);
            }
        }
        let small_frame: Vec<_> = mesh.projected_vertices(640, 160).collect();
        assert!(
            mesh.indices
                .iter()
                .any(|&index| small_frame[index as usize][1].abs() > 1.0)
        );
    }
}
