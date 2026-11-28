use anyhow::{Context, Result, bail, ensure};
use glam::{Quat, Vec2, Vec3, Vec4};
use hair::ROOT_SRGB;
use std::{f32::consts::TAU, io::Cursor};

use crate::{
    Controls,
    guide_followers::{FOLLOWERS_PER_GUIDE, for_each_follower_line},
    guide_neighbors::{GuideNeighbors, is_accent_guide},
    hair_roots::{back_hair_roots, checked_triangles},
    hair_rope::{
        FRAME_SECONDS, HairMotion, MAX_ROOT_LINE_WIDTH, MAX_SEGMENTS, MAX_TAPER_START_PERCENT,
        RopeGuides, rod_rest_units,
    },
    obstacle::{BODY_OBSTACLES, HEAD, HEAD_CENTER},
    raster::{Alpha, Camera, Finish, HairWidths, Material, Surface, Texture, Vertex},
    solver::{HAIR_REACH_RADIUS, Solver},
    tip_rounding::{RootRounding, StrandPoint, for_each_rounded_span},
    water::WaterPass,
};

const AVATAR: &[u8] = include_bytes!("../assets/avatar.glb");
const CLOTHING_MATERIAL: &str = "N00_005_01_Shoes_01_CLOTH (Instance)";
const WORLD_FLOW_DOWN: Vec3 = Vec3::NEG_Y;
const FOLLOWER_DRIFT_HZ: f32 = 0.55;
const ROOT_TAPER_LINKS: f32 = 4.0;
const ROOT_TAPER_MAX_PROGRESS: f32 = 0.55;
// Opaque texel (452, 466) from the lighter strip in the embedded Back Hair atlas.
const ACCENT_HAIR_SRGB: [u8; 3] = [142, 125, 175];
const PENULTIMATE_TIP_ALPHA: f32 = 0.66;
const FINAL_TIP_ALPHA: f32 = 0.50;
const TIP_ALPHA_LINKS: usize = 5;

struct Part {
    vertices: Vec<Vertex>,
    triangles: Vec<[u32; 3]>,
    material: Material,
    back_hair: bool,
}

#[derive(Default)]
pub(crate) struct DrawCounts {
    pub(crate) triangles: usize,
    pub(crate) hair_segments: usize,
    pub(crate) follower_segments: usize,
    pub(crate) segments: usize,
}

#[derive(Clone, Default)]
struct GuideCurve {
    points: [Vec3; MAX_SEGMENTS + 2],
    count: usize,
}

impl GuideCurve {
    fn points(&self) -> &[Vec3] {
        &self.points[..self.count]
    }
}

struct PreviewHair {
    neighbors: GuideNeighbors,
    curves: Vec<GuideCurve>,
    phase: f32,
    translucent_tips: Vec<TipStroke>,
}

struct TipStroke {
    start: Vec3,
    end: Vec3,
    midpoint: Option<Vec3>,
    depth: f32,
    color: [u8; 3],
    alpha: f32,
    widths: HairWidths,
}

pub(crate) struct Scene {
    width: u32,
    height: u32,
    parts: Vec<Part>,
    body_bounds: (Vec3, Vec3),
    textures: Vec<Texture>,
    solver: Option<Solver>,
    ropes: Option<RopeGuides>,
    preview_hair: Option<PreviewHair>,
    water: Option<WaterPass>,
    camera_scale: Option<f32>,
    camera_center: Option<Vec3>,
    base_key: Option<([f32; 5], bool, bool)>,
    base_pixels: Vec<u8>,
    base_depth: Vec<f32>,
    depth: Vec<f32>,
}

impl Scene {
    pub(crate) fn new(width: u32, height: u32, controls: Controls) -> Result<Self> {
        let asset = gltf::Gltf::from_slice(AVATAR).context("parse embedded reference avatar")?;
        let blob = asset
            .blob
            .as_deref()
            .context("avatar GLB has no embedded buffer")?;
        let textures = asset
            .images()
            .map(|image| match image.source() {
                gltf::image::Source::View {
                    view,
                    mime_type: "image/png",
                } => decode_texture(&blob[view.offset()..view.offset() + view.length()]),
                _ => bail!("expected an embedded PNG atlas"),
            })
            .collect::<Result<Vec<_>>>()?;
        let mut parts = asset
            .meshes()
            .flat_map(|mesh| mesh.primitives())
            .map(|primitive| load_part(primitive, blob, controls.layers.jacket))
            .collect::<Result<Vec<_>>>()?;
        // Masked/opaque surfaces establish the depth used by eye overlays.
        parts.sort_by_key(|part| matches!(part.material.alpha, Alpha::Blend));
        let hair_bounds = back_hair_bounds(&parts);
        let rods = controls.hair_motion == Some(HairMotion::Rod) && !controls.water;
        let (mut roots, base_count) = back_hair_roots(rods)?;
        let preview_hair = rods.then(|| PreviewHair {
            neighbors: GuideNeighbors::new(&roots),
            curves: vec![GuideCurve::default(); roots.len()],
            phase: 0.0,
            translucent_tips: Vec::with_capacity(
                TIP_ALPHA_LINKS * (1 + FOLLOWERS_PER_GUIDE) * roots.len(),
            ),
        });
        let pose = world_to_avatar(controls);
        let ropes = controls
            .hair_motion
            .filter(|_| !controls.water)
            .map(|motion| {
                let tip_y = hair_bounds.map_or(0.75, |(low, _)| low.y);
                if rods {
                    RopeGuides::with_extra_roots(&roots, base_count, tip_y, pose, motion)
                } else {
                    RopeGuides::new(&roots, tip_y, pose, motion)
                }
            });
        let solver = (ropes.is_none() || controls.layers.field).then(|| {
            roots.truncate(base_count);
            Solver::new(WORLD_FLOW_DOWN, pose, roots)
        });
        let body_bounds = parts.iter().flat_map(|part| &part.vertices).fold(
            (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
            |(minimum, maximum), vertex| {
                (minimum.min(vertex.position), maximum.max(vertex.position))
            },
        );
        let viewport = Vec2::new(width as f32, height as f32);
        let (camera_scale, camera_center) = if cfg!(target_os = "linux") {
            let (scale, center) = hair_bounds
                .filter(|_| rods)
                .and_then(|bounds| rest_hair_frame(viewport, bounds))
                .unwrap_or_else(|| {
                    let unrolled_camera = |yaw| {
                        Camera::new(
                            viewport,
                            yaw,
                            Quat::IDENTITY,
                            body_bounds,
                            HEAD_CENTER,
                            HAIR_REACH_RADIUS,
                            None,
                        )
                    };
                    (
                        unrolled_camera(165.0_f32.to_radians()).scale,
                        unrolled_camera(controls.yaw).center,
                    )
                });
            (Some(scale), Some(center))
        } else {
            (None, None)
        };
        let count = width as usize * height as usize;
        Ok(Self {
            width,
            height,
            parts,
            body_bounds,
            textures,
            solver,
            ropes,
            preview_hair,
            water: controls.water.then(WaterPass::default),
            camera_scale,
            camera_center,
            base_key: None,
            base_pixels: vec![0; count * 4],
            base_depth: vec![0.0; count],
            depth: vec![0.0; count],
        })
    }

    pub(crate) fn advance(&mut self, controls: Controls) {
        let pose = world_to_avatar(controls);
        if let Some(solver) = &mut self.solver {
            solver.step(pose, controls.tip_spread, controls.flow);
        }
        if let Some(ropes) = &mut self.ropes {
            ropes.advance(pose, controls.rod_tuning);
        }
        if let Some(hair) = &mut self.preview_hair {
            hair.phase = (hair.phase + TAU * FOLLOWER_DRIFT_HZ * FRAME_SECONDS).rem_euclid(TAU);
        }
        if let Some(water) = &mut self.water {
            water.advance(controls.flow.speed);
        }
    }

    pub(crate) fn guide_count(&self) -> usize {
        self.ropes.as_ref().map_or_else(
            || self.solver.as_ref().map_or(0, Solver::guide_count),
            RopeGuides::len,
        )
    }

    #[cfg(target_os = "trueos")]
    pub(crate) fn resize(&mut self, width: u32, height: u32) {
        self.width = width;
        self.height = height;
        let count = width as usize * height as usize;
        self.base_pixels.resize(count * 4, 0);
        self.base_depth.resize(count, 0.0);
        self.depth.resize(count, 0.0);
        self.camera_scale = None;
        self.base_key = None;
    }

    pub(crate) fn draw(&mut self, controls: Controls, pixels: &mut [u8]) -> DrawCounts {
        let layers = controls.layers;
        let rod_hair = layers.hair && self.preview_hair.is_some();
        let reference_hair = layers.hair && self.preview_hair.is_none();
        let mut camera = Camera::new(
            Vec2::new(self.width as f32, self.height as f32),
            controls.yaw,
            camera_rotation(controls),
            self.body_bounds,
            HEAD_CENTER,
            HAIR_REACH_RADIUS,
            self.camera_scale,
        );
        self.camera_scale.get_or_insert(camera.scale);
        #[cfg(target_os = "linux")]
        {
            camera.scale *= controls.zoom;
        }
        if let Some(center) = self.camera_center {
            camera.center = center;
        }
        let key = (
            [
                controls.yaw,
                controls.roll,
                controls.tilt,
                controls.view_orbit,
                camera.scale,
            ],
            layers.avatar,
            reference_hair,
        );
        if self.base_key != Some(key) {
            let mut base = Surface::new(
                self.width,
                self.height,
                &mut self.base_pixels,
                &mut self.base_depth,
            );
            base.clear();
            for part in &self.parts {
                let visible = if part.back_hair {
                    reference_hair
                } else {
                    layers.avatar
                };
                if visible {
                    let texture = part.material.texture.map(|index| &self.textures[index]);
                    base.mesh(
                        camera,
                        &part.vertices,
                        &part.triangles,
                        &part.material,
                        texture,
                    );
                }
            }
            self.base_key = Some(key);
        }
        pixels.copy_from_slice(&self.base_pixels);
        self.depth.copy_from_slice(&self.base_depth);
        let mut target = Surface::new(self.width, self.height, pixels, &mut self.depth);
        if layers.reach {
            target.reach_sphere(camera, HEAD_CENTER, HAIR_REACH_RADIUS);
        }
        let mut drawn = DrawCounts::default();
        if let (Some(water), Some(solver)) = (&mut self.water, &self.solver) {
            water.rebuild(solver, controls.water_volume);
            target.water_mesh(camera, &water.vertices, &water.triangles);
            drawn.triangles = water.triangles.len();
        } else {
            if rod_hair && let (Some(ropes), Some(hair)) = (&self.ropes, &mut self.preview_hair) {
                let tuning = controls.rod_tuning;
                let root_width = tuning.root_line_width.clamp(1, MAX_ROOT_LINE_WIDTH);
                let root_width = f32::from(root_width);
                let extra_width = root_width - 1.0;
                let taper_start =
                    f32::from(tuning.taper_start_percent.min(MAX_TAPER_START_PERCENT)) / 100.0;
                hair.translucent_tips.clear();
                ropes.for_each_preview_curve(|index, points| {
                    let curve = &mut hair.curves[index];
                    curve.count = points.len();
                    curve.points[..curve.count].copy_from_slice(points);
                });
                let mut strand = [StrandPoint::default(); MAX_SEGMENTS + 2];
                for (index, curve) in hair.curves.iter().enumerate() {
                    let points = curve.points();
                    let color = if tuning.two_tone && is_accent_guide(index) {
                        ACCENT_HAIR_SRGB
                    } else {
                        ROOT_SRGB
                    };
                    let rod_segments = points.len() - 2;
                    let rest_scale = rod_rest_units(rod_segments, rod_segments).recip();
                    let split_start = rod_rest_units(rod_segments - 2, rod_segments) * rest_scale;
                    let taper_scale = (ROOT_TAPER_LINKS * rest_scale)
                        .min(ROOT_TAPER_MAX_PROGRESS)
                        .min(split_start - taper_start)
                        .recip();
                    let width = |progress: f32| {
                        root_width - extra_width * (progress - taper_start) * taper_scale
                    };
                    let mut span = |from: StrandPoint,
                                    to: StrandPoint,
                                    mid: Option<StrandPoint>,
                                    links_from_tip: usize| {
                        if let Some(alpha) = tip_opacity(links_from_tip) {
                            let midpoint = mid.map(|point| point.position);
                            hair.translucent_tips.push(TipStroke {
                                start: from.position,
                                end: to.position,
                                midpoint,
                                depth: camera.depth(
                                    midpoint
                                        .unwrap_or_else(|| from.position.lerp(to.position, 0.5)),
                                ),
                                color,
                                alpha,
                                widths: HairWidths {
                                    start: width(from.progress),
                                    end: width(to.progress),
                                    cap: root_width,
                                },
                            });
                            return;
                        }

                        let mut line = |a: StrandPoint, b: StrandPoint| {
                            if root_width == 1.0 {
                                target.hair_line(camera, a.position, b.position, color);
                            } else {
                                target.tapered_hair_line(
                                    camera,
                                    a.position,
                                    b.position,
                                    width(a.progress),
                                    width(b.progress),
                                    root_width,
                                    color,
                                );
                            }
                        };
                        if let Some(mid) = mid {
                            line(from, mid);
                            line(mid, to);
                        } else {
                            line(from, to);
                        }
                    };
                    for (knot, (&position, vertex)) in points.iter().zip(&mut strand).enumerate() {
                        *vertex = StrandPoint {
                            position,
                            progress: rod_rest_units(knot.saturating_sub(1), rod_segments)
                                * rest_scale,
                        };
                    }
                    drawn.hair_segments += for_each_rounded_span(
                        &strand[..points.len()],
                        RootRounding::Launch {
                            fade_links: TIP_ALPHA_LINKS,
                        },
                        &mut span,
                    );
                    for (rank, neighbor) in hair
                        .neighbors
                        .for_guide(index, tuning.two_tone)
                        .into_iter()
                        .enumerate()
                    {
                        if let Some(neighbor) = neighbor {
                            let mut count = 0;
                            for_each_follower_line(
                                index,
                                rank,
                                points,
                                hair.curves[neighbor].points(),
                                hair.phase,
                                tuning.two_tone,
                                |start, end, from, to| {
                                    if count == 0 {
                                        strand[0] = StrandPoint {
                                            position: start,
                                            progress: from,
                                        };
                                        count = 1;
                                    }
                                    strand[count] = StrandPoint {
                                        position: end,
                                        progress: to,
                                    };
                                    count += 1;
                                },
                            );
                            drawn.follower_segments += for_each_rounded_span(
                                &strand[..count],
                                RootRounding::Follower,
                                &mut span,
                            );
                        }
                    }
                }
                hair.translucent_tips
                    .sort_unstable_by(|a, b| a.depth.total_cmp(&b.depth));
                for tip in &hair.translucent_tips {
                    target.tip_hair_line(
                        camera,
                        tip.start,
                        tip.end,
                        tip.midpoint,
                        tip.color,
                        tip.alpha,
                        tip.widths,
                    );
                }
            }
            if layers.field
                && let Some(solver) = &self.solver
            {
                drawn.segments += solver.for_each_field_line(|start, end, speed, change| {
                    let value = if controls.speed_color { speed } else { change };
                    target.flow_line(camera, start, end, value, 0.24);
                });
            }
            if layers.guides && !rod_hair {
                if let Some(ropes) = &self.ropes {
                    drawn.segments += ropes.for_each_line(|start, end, shade| {
                        target.guide_line(camera, start, end, shade);
                    });
                } else if let Some(solver) = &self.solver {
                    let opacity = if cfg!(target_os = "trueos") {
                        0.24
                    } else {
                        0.50
                    };
                    drawn.segments += solver.for_each_guide_line(|_, start, end, speed, change| {
                        let value = if controls.speed_color { speed } else { change };
                        target.flow_line(camera, start, end, value, opacity);
                    });
                }
            }
        }
        if layers.body_obstacles {
            let color = Vec3::new(0.45, 0.77, 0.94);
            for shape in BODY_OBSTACLES {
                target.ellipsoid(camera, shape, color);
            }
        }
        if layers.sphere {
            target.ellipsoid(camera, HEAD, Vec3::ONE);
        }
        drawn
    }
}

fn tip_opacity(links_from_tip: usize) -> Option<f32> {
    if links_from_tip >= TIP_ALPHA_LINKS {
        return None;
    }
    if links_from_tip == 0 {
        return Some(FINAL_TIP_ALPHA);
    }
    let progress = (links_from_tip - 1) as f32 / (TIP_ALPHA_LINKS - 1) as f32;
    Some(PENULTIMATE_TIP_ALPHA + (1.0 - PENULTIMATE_TIP_ALPHA) * progress)
}

fn back_hair_bounds(parts: &[Part]) -> Option<(Vec3, Vec3)> {
    let mut positions = parts
        .iter()
        .filter(|part| part.back_hair)
        .flat_map(|part| &part.vertices)
        .map(|vertex| vertex.position);
    let first = positions.next()?;
    Some(positions.fold((first, first), |(low, high), point| {
        (low.min(point), high.max(point))
    }))
}

fn rest_hair_frame(viewport: Vec2, (low, high): (Vec3, Vec3)) -> Option<(f32, Vec3)> {
    let span = high - low;
    if span.y <= 0.0 {
        return None;
    }
    // The laid-down locks occupy slightly less height than the source mesh.
    // Frame the visible back hair at a fixed magnification for comparisons.
    let horizontal_span = span.x.hypot(span.z).max(f32::EPSILON);
    let scale = (0.97 * viewport.y / span.y).min(0.90 * viewport.x / horizontal_span);
    let center = (low + high) * 0.5 - Vec3::Y * (0.025 * span.y);
    Some((scale, center))
}

fn camera_rotation(controls: Controls) -> Quat {
    Quat::from_rotation_y(controls.view_orbit) * world_to_avatar(controls)
}

#[cfg(all(test, target_os = "linux"))]
fn headband_fixation_percent(controls: Controls) -> f32 {
    let spawn_direction = world_to_avatar(controls).conjugate() * Vec3::NEG_Y;
    crate::hair_rope::fixation_percent_for(spawn_direction)
}

fn world_to_avatar(controls: Controls) -> Quat {
    let toward = Camera::view_direction(controls.yaw);
    let right = Vec3::Y.cross(toward).normalize();
    let spin = if cfg!(target_os = "linux") {
        Quat::from_axis_angle(toward, controls.roll)
    } else {
        Quat::from_rotation_z(-controls.roll)
    };
    // Inverse of the avatar tilting first, then spinning in the screen plane.
    Quat::from_axis_angle(right, -controls.tilt) * spin
}

fn load_part(primitive: gltf::Primitive<'_>, blob: &[u8], show_jacket: bool) -> Result<Part> {
    ensure!(
        primitive.mode() == gltf::mesh::Mode::Triangles,
        "expected triangles in the static avatar"
    );
    let reader = primitive.reader(|_| Some(blob));
    let positions = reader
        .read_positions()
        .context("avatar is missing positions")?;
    let normals = reader.read_normals().context("avatar is missing normals")?;
    let uv = reader
        .read_tex_coords(0)
        .context("avatar is missing UVs")?
        .into_f32();
    ensure!(
        positions.len() == normals.len() && positions.len() == uv.len(),
        "inconsistent mesh vertex streams"
    );
    let vertices: Vec<_> = positions
        .zip(normals)
        .zip(uv)
        .map(|((position, normal), uv)| Vertex {
            position: Vec3::from_array(position),
            normal: Vec3::from_array(normal).normalize_or_zero(),
            uv: Vec2::from_array(uv),
        })
        .collect();
    let indices: Vec<_> = reader
        .read_indices()
        .context("avatar is missing triangle indices")?
        .into_u32()
        .collect();
    let mut triangles = checked_triangles(&indices, vertices.len())
        .context("avatar mesh")?
        .to_vec();
    let source = primitive.material();
    if !show_jacket && source.name() == Some(CLOTHING_MATERIAL) {
        // The fixture packs the jacket in its own UV island, left of the skirt and shoes.
        triangles.retain(|triangle| triangle.iter().any(|&i| vertices[i as usize].uv.x >= 0.65));
    }
    let pbr = source.pbr_metallic_roughness();
    let material = Material {
        texture: pbr
            .base_color_texture()
            .map(|info| info.texture().source().index()),
        factor: Vec4::from_array(pbr.base_color_factor()),
        alpha: match source.alpha_mode() {
            gltf::material::AlphaMode::Opaque => Alpha::Opaque,
            gltf::material::AlphaMode::Mask => Alpha::Mask(source.alpha_cutoff().unwrap_or(0.5)),
            gltf::material::AlphaMode::Blend => Alpha::Blend,
        },
        double_sided: source.double_sided(),
        finish: (!source.unlit()).then(|| Finish {
            roughness: pbr.roughness_factor(),
            metallic: pbr.metallic_factor(),
        }),
    };
    Ok(Part {
        vertices,
        triangles,
        material,
        back_hair: source.name() == Some("Back Hair"),
    })
}

fn decode_texture(bytes: &[u8]) -> Result<Texture> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info()?;
    let mut bytes = vec![
        0;
        reader
            .output_buffer_size()
            .context("avatar PNG too large")?
    ];
    let image = reader.next_frame(&mut bytes)?;
    let bytes = &bytes[..image.buffer_size()];
    let pixels = match image.color_type {
        png::ColorType::Rgba => bytes.as_chunks::<4>().0.to_vec(),
        png::ColorType::Rgb => bytes
            .as_chunks::<3>()
            .0
            .iter()
            .map(|&[r, g, b]| [r, g, b, 255])
            .collect(),
        _ => bail!("expected an RGB or RGBA atlas"),
    };
    Ok(Texture {
        width: image.width,
        height: image.height,
        pixels,
    })
}

#[cfg(test)]
fn reference_back_hair() -> Part {
    let asset = gltf::Gltf::from_slice(AVATAR).unwrap();
    let primitive = asset
        .meshes()
        .flat_map(|mesh| mesh.primitives())
        .find(|primitive| primitive.material().name() == Some("Back Hair"))
        .unwrap();
    load_part(primitive, asset.blob.as_deref().unwrap(), true).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{hair_rod::HEADBAND_LINK_COUNT, hair_roots::reference_roots};

    #[test]
    fn last_five_links_fade_to_half_opacity() {
        for (link, expected) in [0.50, 0.66, 0.745, 0.83, 0.915].into_iter().enumerate() {
            assert!((tip_opacity(link).unwrap() - expected).abs() < 1.0e-6);
        }
        assert_eq!(tip_opacity(5), None);
    }

    #[test]
    fn rod_hair_draws_two_tones_and_two_interpolated_paths_per_guide() {
        let (roots, base) = back_hair_roots(true).unwrap();
        assert_eq!(base, 150);
        assert_eq!(&roots[..base], reference_roots());
        assert_eq!(roots.len(), 225);

        let mut controls = Controls {
            hair_motion: Some(HairMotion::Rod),
            yaw: core::f32::consts::PI,
            ..Controls::default()
        };
        controls.layers.avatar = false;
        controls.layers.body_obstacles = false;
        controls.layers.guides = false;
        controls.layers.field = false;
        let mut scene = Scene::new(240, 180, controls).unwrap();
        let mut pixels = vec![0; 240 * 180 * 4];
        let drawn = scene.draw(controls, &mut pixels);
        let hair = scene.preview_hair.as_ref().unwrap();
        assert_eq!(hair.curves.len(), roots.len());
        assert!((0..roots.len()).all(|index| {
            hair.neighbors
                .for_guide(index, controls.rod_tuning.two_tone)
                .into_iter()
                .all(|guide| guide.is_some())
        }));
        let mut links = 0;
        scene.ropes.as_ref().unwrap().for_each_curve(|_, points| {
            links += points.len() - 1;
        });
        let rounded_links = drawn.hair_segments;
        let max_rounded_links = links + 6 * roots.len();
        assert!((links + 3 * roots.len()..=max_rounded_links).contains(&rounded_links));
        assert!(
            (FOLLOWERS_PER_GUIDE * (max_rounded_links - HEADBAND_LINK_COUNT * roots.len())
                ..=FOLLOWERS_PER_GUIDE * (max_rounded_links - roots.len()))
                .contains(&drawn.follower_segments)
        );
        assert_eq!(drawn.triangles, 0);
        assert_eq!(drawn.segments, 0);
        assert_eq!(scene.guide_count(), roots.len());
        let [r, g, b] = ROOT_SRGB;
        let root_color = [r, g, b, 255];
        let [r, g, b] = ACCENT_HAIR_SRGB;
        let accent_color = [r, g, b, 255];
        assert!(pixels.as_chunks::<4>().0.contains(&root_color));
        assert!(pixels.as_chunks::<4>().0.contains(&accent_color));
        let translucent_links = hair.translucent_tips.len();
        assert!(translucent_links > 2 * (1 + FOLLOWERS_PER_GUIDE) * roots.len());
        assert!(
            hair.translucent_tips
                .iter()
                .any(|tip| tip.color == ACCENT_HAIR_SRGB)
        );

        controls.layers.guides = true;
        let both = scene.draw(controls, &mut pixels);
        assert_eq!(both.hair_segments, rounded_links);
        assert_eq!(both.follower_segments, drawn.follower_segments);
        assert_eq!(both.segments, 0);

        let count_hair_pixels = |pixels: &[u8]| {
            pixels
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|&&pixel| pixel == root_color || pixel == accent_color)
                .count()
        };
        let narrow_pixels = count_hair_pixels(&pixels);

        controls.rod_tuning.root_line_width = MAX_ROOT_LINE_WIDTH;
        let wide = scene.draw(controls, &mut pixels);
        assert_eq!(wide.hair_segments, rounded_links);
        assert_eq!(wide.follower_segments, drawn.follower_segments);
        let wide_pixels = count_hair_pixels(&pixels);
        assert!(wide_pixels > narrow_pixels);

        controls.rod_tuning.taper_start_percent = MAX_TAPER_START_PERCENT;
        let delayed = scene.draw(controls, &mut pixels);
        assert_eq!(delayed.follower_segments, drawn.follower_segments);
        assert!(count_hair_pixels(&pixels) > wide_pixels);

        controls.rod_tuning.two_tone = false;
        let uniform = scene.draw(controls, &mut pixels);
        assert_eq!(uniform.hair_segments, rounded_links);
        assert_eq!(uniform.follower_segments, drawn.follower_segments);
        assert!(pixels.as_chunks::<4>().0.contains(&root_color));
        assert!(!pixels.as_chunks::<4>().0.contains(&accent_color));
        let tips = &scene.preview_hair.as_ref().unwrap().translucent_tips;
        assert_eq!(tips.len(), translucent_links);
        assert!(tips.iter().all(|tip| tip.color == ROOT_SRGB));
        assert!(tips.iter().any(|tip| tip.widths.start > 1.0));

        controls.layers.hair = false;
        let guides = scene.draw(controls, &mut pixels);
        assert_eq!(guides.hair_segments, 0);
        assert_eq!(guides.follower_segments, 0);
        assert_eq!(guides.segments, links);
        assert!(!pixels.as_chunks::<4>().0.contains(&root_color));
    }

    #[test]
    fn accessory_primitives_use_their_authored_finishes() {
        let asset = gltf::Gltf::from_slice(AVATAR).unwrap();
        let blob = asset.blob.as_deref().unwrap();
        let accessory = asset
            .meshes()
            .find(|mesh| mesh.name() == Some("Hair Accessories"))
            .unwrap();
        let mut parts = accessory
            .primitives()
            .map(|part| load_part(part, blob, true).unwrap());
        let stars = parts.next().unwrap();
        let pins = parts.next().unwrap();
        assert!(parts.next().is_none());
        assert_eq!(stars.material.texture, pins.material.texture);
        for (part, count, roughness, metallic) in [(stars, 19, 0.24, 0.90), (pins, 34, 0.65, 0.0)] {
            let finish = part.material.finish.unwrap();
            assert_eq!(part.triangles.len(), count);
            assert_eq!((finish.roughness, finish.metallic), (roughness, metallic));
            assert!(matches!(part.material.alpha, Alpha::Mask(0.5)));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn zoom_rebuilds_the_cached_avatar_and_can_return_to_the_close_up() {
        let mut controls = Controls {
            yaw: core::f32::consts::PI,
            ..Controls::default()
        };
        controls.layers.hair = false;
        controls.layers.body_obstacles = false;
        let mut scene = Scene::new(240, 180, controls).unwrap();
        let mut pixels = vec![0; 240 * 180 * 4];
        scene.draw(controls, &mut pixels);
        let close_up = pixels.clone();
        let fitted_scale = scene.camera_scale;

        controls.zoom = 0.5;
        scene.draw(controls, &mut pixels);
        assert_ne!(pixels, close_up);
        assert_eq!(scene.camera_scale, fitted_scale);

        controls.zoom = 1.0;
        scene.draw(controls, &mut pixels);
        assert_eq!(pixels, close_up);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn mouse_roll_turns_clockwise_in_the_screen_plane() {
        let controls = Controls {
            roll: core::f32::consts::FRAC_PI_2,
            ..Controls::default()
        };
        let toward = Camera::view_direction(controls.yaw);
        let right = Vec3::Y.cross(toward).normalize();
        let up = toward.cross(right);
        let spin = world_to_avatar(controls);
        assert!((spin * toward).distance(toward) < 1e-6);
        assert!((spin * right).distance(up) < 1e-6);
        assert!((spin * up).distance(-right) < 1e-6);
    }

    #[test]
    fn tilt_reaches_horizontal_toward_and_away_from_the_camera() {
        for direction in [-1.0, 1.0] {
            let controls = Controls {
                tilt: direction * crate::TILT_LIMIT,
                ..Controls::default()
            };
            let toward = Camera::view_direction(controls.yaw);
            let avatar_up = world_to_avatar(controls).conjugate() * Vec3::Y;
            assert!(avatar_up.y.abs() < 1e-6);
            assert!(direction * avatar_up.dot(toward) > 0.99);
        }
    }

    #[test]
    fn camera_orbit_turns_around_avatar_up_without_changing_pose() {
        let controls = Controls {
            yaw: 0.31,
            roll: 1.2,
            tilt: 0.6,
            ..Controls::default()
        };
        let side = Controls {
            view_orbit: core::f32::consts::FRAC_PI_2,
            ..controls
        };
        let toward = Camera::view_direction(controls.yaw);
        let initial_view = camera_rotation(controls) * toward;
        let side_view = camera_rotation(side) * toward;
        assert_eq!(world_to_avatar(side), world_to_avatar(controls));
        assert!((initial_view.y - side_view.y).abs() < 1e-6);
        assert!(
            Vec2::new(initial_view.x, initial_view.z)
                .dot(Vec2::new(side_view.x, side_view.z))
                .abs()
                < 1e-6
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn viewing_an_inverted_avatar_from_the_side_keeps_the_inverted_cap() {
        let upright = Controls::default();
        let inverted = Controls {
            roll: core::f32::consts::PI,
            ..upright
        };
        assert_eq!(headband_fixation_percent(upright), 50.0);
        assert_eq!(headband_fixation_percent(inverted), 0.0);
        assert_eq!(
            headband_fixation_percent(Controls {
                view_orbit: core::f32::consts::FRAC_PI_2,
                ..inverted
            }),
            0.0
        );
    }

    #[test]
    fn evaluation_sphere_fits_close_to_the_resting_back_hair() {
        let hair = reference_back_hair();
        let radius = hair
            .vertices
            .iter()
            .map(|vertex| vertex.position.distance(HEAD_CENTER))
            .fold(0.0, f32::max);
        assert!((radius..radius + 0.03).contains(&HAIR_REACH_RADIUS));
    }

    #[test]
    fn roots_use_all_authored_vertices() {
        let roots = reference_roots();
        assert_eq!(roots.len(), 150);
        let (min, max) = roots.iter().fold(
            (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
            |(min, max), &root| (min.min(root), max.max(root)),
        );
        let span = max - min;
        assert!((0.12..0.17).contains(&span.x));
        assert!((0.08..0.11).contains(&span.y));
        assert!((0.05..0.08).contains(&span.z));
        assert!(min.y < HEAD_CENTER.y && max.y > HEAD_CENTER.y && min.z > HEAD_CENTER.z);
    }
}
