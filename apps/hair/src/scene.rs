use anyhow::{Context, Result, bail, ensure};
use glam::{Mat4, Quat, Vec2, Vec3, Vec4};
use hair::{BackHairLines, FOLLOWER_DRIFT_HZ, HairLine, ROOT_LINE_WIDTH_PX};
use std::{f32::consts::TAU, io::Cursor};

use crate::{
    Controls,
    hair_roots::{back_hair_roots, checked_triangles},
    hair_rope::{FRAME_SECONDS, GuidePose, HairMotion, MAX_SEGMENTS, RopeGuides},
    obstacle::{BODY_OBSTACLES, HEAD, HEAD_CENTER},
    outline::{ContourSmoothing, DEFAULT_CONTOUR_LEVEL, OutlineMode, contour_color},
    raster::{
        Alpha, Camera, ContourCoverage, ContourEdges, Finish, HairColors, HairWidths, Material,
        Surface, Texture, Vertex,
    },
    solver::{HAIR_REACH_RADIUS, Solver},
    water::WaterPass,
};
#[cfg(target_os = "linux")]
use crate::{curl_motion::CurlMesh, head_skin::HeadSkin};

const AVATAR: &[u8] = include_bytes!("../assets/avatar.glb");
const CLOTHING_MATERIAL: &str = "N00_005_01_Shoes_01_CLOTH (Instance)";
const WORLD_FLOW_DOWN: Vec3 = Vec3::NEG_Y;

struct Part {
    vertices: Vec<Vertex>,
    triangles: Vec<[u32; 3]>,
    material: Material,
    back_hair: bool,
    outline_edges: Option<ContourEdges>,
    head: Option<HeadPart>,
    #[cfg(target_os = "linux")]
    curls: Option<CurlMesh>,
    #[cfg(target_os = "linux")]
    band_pendant: Option<HeadPart>,
}

struct HeadPart {
    weights: Vec<[f32; 2]>,
    vertices: Vec<Vertex>,
    triangles: Vec<[u32; 3]>,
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
    lines: BackHairLines,
    curves: Vec<GuideCurve>,
    phase: f32,
    translucent_tips: Vec<(f32, HairLine)>,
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
    base_key: Option<([f32; 6], bool, bool, OutlineMode, ContourStyle)>,
    base_pixels: Vec<u8>,
    base_depth: Vec<f32>,
    depth: Vec<f32>,
    contour_coverage: ContourCoverage,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ContourStyle {
    level: u8,
    smoothing: ContourSmoothing,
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
        #[cfg(target_os = "linux")]
        let skin = controls.head_motion.map(|_| HeadSkin::load()).transpose()?;
        let mut parts = asset
            .meshes()
            .flat_map(|mesh| mesh.primitives())
            .map(|primitive| {
                #[cfg(target_os = "linux")]
                let material = primitive.material().name();
                let part = load_part(primitive, blob, controls.layers.jacket)?;
                #[cfg(target_os = "linux")]
                let part = {
                    let mut part = part;
                    if controls.curl_demo && material == Some("Hair") {
                        part.curls = Some(CurlMesh::split(&part.vertices, &mut part.triangles)?);
                    }
                    if controls.curl_demo && material == Some("Hair Accessory Stars") {
                        part.bind_band_pendant()?;
                    }
                    if let Some(skin) = &skin
                        && !part.back_hair
                    {
                        part.bind_head(skin, material);
                    }
                    part
                };
                Ok(part)
            })
            .collect::<Result<Vec<_>>>()?;
        // Masked/opaque surfaces establish the depth used by eye overlays.
        parts.sort_by_key(|part| matches!(part.material.alpha, Alpha::Blend));
        let hair_bounds = back_hair_bounds(&parts);
        let rods = controls.hair_motion == Some(HairMotion::Rod) && !controls.water;
        let (mut roots, base_count) = back_hair_roots(rods)?;
        let preview_hair = rods.then(|| PreviewHair {
            lines: BackHairLines::default(),
            curves: vec![GuideCurve::default(); roots.len()],
            phase: 0.0,
            translucent_tips: Vec::new(),
        });
        let pose = world_to_avatar(controls);
        let ropes = controls
            .hair_motion
            .filter(|_| !controls.water)
            .map(|motion| {
                let tip_y = hair_bounds.map_or(0.75, |(low, _)| low.y);
                if let Some(head) = head_guide_pose(controls) {
                    RopeGuides::for_preview_head(&roots, base_count, tip_y, head)
                } else if rods {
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
        let (camera_scale, camera_center) = if controls.curl_demo {
            let scale = (viewport.y / 0.53).min(viewport.x / 0.57);
            (Some(scale), Some(HEAD_CENTER - 0.04 * Vec3::Y))
        } else if cfg!(target_os = "linux") {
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
            contour_coverage: ContourCoverage::default(),
        })
    }

    pub(crate) fn advance(&mut self, controls: Controls) {
        let pose = world_to_avatar(controls);
        if let Some(solver) = &mut self.solver {
            solver.step(pose, controls.tip_spread, controls.flow);
        }
        if let Some(ropes) = &mut self.ropes {
            if let Some(head) = head_guide_pose(controls) {
                ropes.advance_preview_head(head, controls.rod_tuning);
            } else {
                ropes.advance(pose, controls.rod_tuning);
            }
        }
        #[cfg(target_os = "linux")]
        if controls.curl_demo {
            let head = head_in_world(controls);
            let wind_at = |point| {
                self.ropes
                    .as_ref()
                    .map_or(Vec3::ZERO, |ropes| ropes.wind_at(point))
            };
            for part in &mut self.parts {
                if let Some(curls) = &mut part.curls {
                    curls.advance(head, FRAME_SECONDS, wind_at);
                }
            }
        }
        if let Some(hair) = &mut self.preview_hair {
            hair.phase = (hair.phase + TAU * FOLLOWER_DRIFT_HZ * FRAME_SECONDS).rem_euclid(TAU);
        }
        if let Some(water) = &mut self.water {
            water.advance(controls.flow.speed);
        }
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn reset_rods(&mut self, controls: Controls) -> Result<()> {
        let (roots, base_count) = back_hair_roots(true)?;
        let tip_y = back_hair_bounds(&self.parts).map_or(0.75, |(low, _)| low.y);
        self.ropes = Some(if let Some(head) = head_guide_pose(controls) {
            RopeGuides::for_preview_head(&roots, base_count, tip_y, head)
        } else {
            RopeGuides::with_extra_roots(
                &roots,
                base_count,
                tip_y,
                world_to_avatar(controls),
                HairMotion::Rod,
            )
        });
        if let Some(hair) = &mut self.preview_hair {
            hair.phase = 0.0;
        }
        if controls.curl_demo {
            let head = head_in_world(controls);
            for part in &mut self.parts {
                if let Some(curls) = &mut part.curls {
                    curls.reset(head);
                }
            }
        }
        Ok(())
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
        let camera_rotation = camera_rotation(controls);
        let mut camera = Camera::new(
            Vec2::new(self.width as f32, self.height as f32),
            controls.yaw,
            camera_rotation,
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
        let animated_avatar = controls.head_motion.is_some() || controls.curl_demo;
        let base_outline = if layers.avatar && !animated_avatar {
            controls.outline
        } else {
            OutlineMode::None
        };
        let contour = ContourStyle {
            level: controls.contour_level,
            smoothing: controls.contour_smoothing,
        };
        let base_contour = if base_outline == OutlineMode::SelectiveContour {
            contour
        } else {
            ContourStyle {
                level: DEFAULT_CONTOUR_LEVEL,
                smoothing: ContourSmoothing::AngleFade,
            }
        };
        let key = (
            [
                controls.yaw,
                controls.roll,
                controls.tilt,
                controls.view_orbit,
                controls.body_yaw,
                camera.scale,
            ],
            layers.avatar,
            reference_hair,
            base_outline,
            base_contour,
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
            draw_outline(
                &mut base,
                camera,
                &self.parts,
                base_outline,
                base_contour,
                false,
                &mut self.contour_coverage,
            );
            self.base_key = Some(key);
        }
        pixels.copy_from_slice(&self.base_pixels);
        self.depth.copy_from_slice(&self.base_depth);
        let mut target = Surface::new(self.width, self.height, pixels, &mut self.depth);
        if layers.avatar {
            #[cfg(target_os = "linux")]
            let (head, pendant_offset) = {
                let head = controls
                    .head_motion
                    .map_or(Mat4::IDENTITY, |[_, head]| head);
                let offset = if controls.curl_demo && controls.flex_curls {
                    self.parts
                        .iter()
                        .find_map(|part| part.curls.as_ref())
                        .map_or(Vec3::ZERO, CurlMesh::pendant_offset)
                } else {
                    Vec3::ZERO
                };
                (head, offset)
            };
            for part in &mut self.parts {
                let texture = part.material.texture.map(|index| &self.textures[index]);
                if let (Some(head), Some(motion)) = (&mut part.head, controls.head_motion) {
                    head.pose(&part.vertices, motion);
                    target.mesh(
                        camera,
                        &head.vertices,
                        &head.triangles,
                        &part.material,
                        texture,
                    );
                }
                #[cfg(target_os = "linux")]
                if let Some(curls) = &mut part.curls {
                    curls.pose(head, controls.flex_curls);
                    target.mesh(
                        camera,
                        &curls.vertices,
                        &curls.triangles,
                        &part.material,
                        texture,
                    );
                }
                #[cfg(target_os = "linux")]
                if let Some(pendant) = &mut part.band_pendant {
                    let pose = head * Mat4::from_translation(pendant_offset);
                    pendant.pose(&part.vertices, [Mat4::IDENTITY, pose]);
                    target.mesh(
                        camera,
                        &pendant.vertices,
                        &pendant.triangles,
                        &part.material,
                        texture,
                    );
                }
            }
            if animated_avatar {
                draw_outline(
                    &mut target,
                    camera,
                    &self.parts,
                    controls.outline,
                    contour,
                    controls.head_motion.is_some(),
                    &mut self.contour_coverage,
                );
            }
        }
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
                let line_colors = [hair::ROOT_SRGB, hair::ACCENT_HAIR_SRGB];
                #[cfg(not(target_os = "linux"))]
                let highlight_colors = line_colors;
                #[cfg(target_os = "linux")]
                let (line_colors, highlight_colors) = {
                    let avatar_to_world = world_to_avatar(controls).conjugate();
                    let view_back =
                        avatar_to_world * (camera_rotation * Camera::view_direction(controls.yaw));
                    let light = crate::sky_light::SkyLight::new(view_back, controls.light_levels);
                    let colors = light.satin_line_colors(line_colors, avatar_to_world * Vec3::Z);
                    (
                        colors,
                        light.satin_highlight_colors(colors, crate::sky_light::HAIR_BAND_SRGB),
                    )
                };
                let lit_color = |line: HairLine| {
                    let index = usize::from(line.color == hair::ACCENT_HAIR_SRGB);
                    HairColors::strand(
                        line_colors[0],
                        line_colors[index],
                        highlight_colors[index],
                        line.highlight_offset
                            .map(|offset| offset - line.root_fade_start),
                        line.highlight_offset,
                    )
                };
                let copy_curve = |index: usize, points: &mut [Vec3]| {
                    let curve = &mut hair.curves[index];
                    curve.count = points.len();
                    curve.points[..curve.count].copy_from_slice(points);
                };
                if controls.head_motion.is_some() && controls.stabilize_head_motion {
                    ropes.for_each_stabilized_preview_curve(copy_curve);
                } else {
                    ropes.for_each_preview_curve(copy_curve);
                }
                [drawn.hair_segments, drawn.follower_segments] = hair.lines.rebuild_preview(
                    hair.curves.len(),
                    |index| hair.curves[index].points(),
                    |index| ropes.rest_shape(index),
                    hair.phase,
                    controls.sun_angle,
                    ropes.follower_sway(),
                    controls.head_motion.map(|[_, head]| head),
                );
                hair.translucent_tips.clear();
                for &line in &hair.lines.strokes {
                    if line.opacity < 1.0 {
                        let center = line
                            .midpoint
                            .unwrap_or_else(|| line.start.lerp(line.end, 0.5));
                        hair.translucent_tips.push((camera.depth(center), line));
                        continue;
                    }
                    let colors = lit_color(line);
                    let mut draw_line = |start, end, start_width, end_width, colors| {
                        target.tapered_hair_line(
                            camera,
                            start,
                            end,
                            start_width,
                            end_width,
                            ROOT_LINE_WIDTH_PX,
                            colors,
                        );
                    };
                    if let Some(midpoint) = line.midpoint {
                        let [start_colors, end_colors] = colors.split();
                        draw_line(
                            line.start,
                            midpoint,
                            line.start_width_px,
                            line.midpoint_width_px,
                            start_colors,
                        );
                        draw_line(
                            midpoint,
                            line.end,
                            line.midpoint_width_px,
                            line.end_width_px,
                            end_colors,
                        );
                    } else {
                        draw_line(
                            line.start,
                            line.end,
                            line.start_width_px,
                            line.end_width_px,
                            colors,
                        );
                    }
                }
                hair.translucent_tips
                    .sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
                for &(_, tip) in &hair.translucent_tips {
                    target.tip_hair_line(
                        camera,
                        tip.start,
                        tip.end,
                        tip.midpoint,
                        lit_color(tip),
                        tip.opacity,
                        HairWidths {
                            start: tip.start_width_px,
                            end: tip.end_width_px,
                            cap: ROOT_LINE_WIDTH_PX,
                        },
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
            let head = controls.head_motion.map_or(HEAD, |[_, head]| {
                HEAD.at(head.transform_point3(HEAD.center))
            });
            target.ellipsoid(camera, head, Vec3::ONE);
        }
        drawn
    }
}

fn draw_outline(
    surface: &mut Surface<'_>,
    camera: Camera,
    parts: &[Part],
    mode: OutlineMode,
    contour: ContourStyle,
    pose_head: bool,
    coverage: &mut ContourCoverage,
) {
    match mode {
        OutlineMode::None => (),
        OutlineMode::InvertedHull => {
            for part in parts.iter().filter(|part| part.outline_edges.is_some()) {
                surface.outline_hull(camera, &part.vertices, &part.triangles);
                if let Some(head) = part.head.as_ref().filter(|_| pose_head) {
                    surface.outline_hull(camera, &head.vertices, &head.triangles);
                }
            }
        }
        OutlineMode::SelectiveContour => {
            coverage.prepare(surface);
            for part in parts {
                if let Some(edges) = &part.outline_edges {
                    let vertices = match &part.head {
                        Some(head) if pose_head => &head.vertices,
                        _ => &part.vertices,
                    };
                    surface.outline_contour(camera, vertices, edges, contour.smoothing, coverage);
                }
            }
            coverage.blend(surface, contour_color(contour.level));
        }
        OutlineMode::SoftSilhouette => surface.outline_silhouette(),
    }
}

#[cfg(target_os = "linux")]
impl Part {
    fn bind_band_pendant(&mut self) -> Result<()> {
        ensure!(
            self.triangles.len() == 19,
            "hairband pendant does not match the accessory mesh"
        );
        self.band_pendant = Some(HeadPart {
            weights: vec![[0.0, 1.0]; self.vertices.len()],
            vertices: self.vertices.clone(),
            triangles: self.triangles.split_off(13),
        });
        Ok(())
    }

    fn bind_head(&mut self, skin: &HeadSkin, material: Option<&str>) {
        let weights: Vec<_> = self
            .vertices
            .iter()
            .map(|vertex| skin.weights(material, vertex.position))
            .collect();
        let mut moving = Vec::new();
        self.triangles.retain(|triangle| {
            let attached = triangle
                .iter()
                .any(|&index| weights[index as usize] != [0.0; 2]);
            if attached {
                moving.push(*triangle);
            }
            !attached
        });
        if !moving.is_empty() {
            self.head = Some(HeadPart {
                weights,
                vertices: self.vertices.clone(),
                triangles: moving,
            });
        }
    }
}

impl HeadPart {
    fn pose(&mut self, bind: &[Vertex], [neck, head]: [Mat4; 2]) {
        for ((vertex, source), &[neck_weight, head_weight]) in
            self.vertices.iter_mut().zip(bind).zip(&self.weights)
        {
            if neck_weight + head_weight > 0.0 {
                let body_weight = 1.0 - neck_weight - head_weight;
                vertex.position = body_weight * source.position
                    + neck_weight * neck.transform_point3(source.position)
                    + head_weight * head.transform_point3(source.position);
                vertex.normal = (body_weight * source.normal
                    + neck_weight * neck.transform_vector3(source.normal)
                    + head_weight * head.transform_vector3(source.normal))
                .normalize_or_zero();
            }
        }
    }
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
    // Reverse the order of avatar tilt, screen-plane roll, and world yaw.
    Quat::from_axis_angle(right, -controls.tilt) * spin * Quat::from_rotation_y(-controls.body_yaw)
}

fn head_guide_pose(controls: Controls) -> Option<GuidePose> {
    controls.head_motion?;
    let body = world_to_avatar(controls).conjugate();
    Some(GuidePose::from_head(head_in_world(controls)).with_body_rotation(body))
}

fn head_in_world(controls: Controls) -> Mat4 {
    let body = world_to_avatar(controls).conjugate();
    let body_from_bind = Mat4::from_rotation_translation(body, HEAD_CENTER - body * HEAD_CENTER);
    body_from_bind
        * controls
            .head_motion
            .map_or(Mat4::IDENTITY, |[_, head]| head)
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
    let outline_edges = matches!(
        source.name(),
        Some("N00_000_00_Face_00_SKIN (Instance)" | "N00_000_00_Body_00_SKIN (Instance)")
    )
    .then(|| ContourEdges::new(&triangles, |index| vertices[index as usize].position));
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
        outline_edges,
        head: None,
        #[cfg(target_os = "linux")]
        curls: None,
        #[cfg(target_os = "linux")]
        band_pendant: None,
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

    #[cfg(target_os = "linux")]
    #[test]
    fn curls_and_ribbons_flex_at_their_tips_and_the_pendant_follows() {
        const CURL_VERTICES: usize = 741;
        const ORIGINAL_FLEX_VERTICES: usize = 909;
        let controls = Controls {
            curl_demo: true,
            ..Controls::default()
        };
        let mut scene = Scene::new(160, 120, controls).unwrap();
        let part = scene
            .parts
            .iter_mut()
            .find(|part| part.curls.is_some())
            .unwrap();
        let curls = part.curls.as_mut().unwrap();
        assert_eq!((part.triangles.len(), curls.triangles.len()), (541, 1856));
        let bind = curls.vertices.clone();
        let head = Mat4::from_rotation_translation(Quat::from_rotation_x(0.06), Vec3::ZERO);
        curls.reset(Mat4::IDENTITY);
        curls.advance(head, FRAME_SECONDS, |_| Vec3::ZERO);
        curls.pose(head, true);
        let mut moving = 0;
        for (before, bent) in bind.iter().zip(&curls.vertices).take(CURL_VERTICES) {
            let attached = head.transform_point3(before.position);
            if before.position.y > 1.466 {
                assert!(attached.abs_diff_eq(bent.position, 1e-6));
            } else if !attached.abs_diff_eq(bent.position, 0.001) {
                moving += 1;
            }
        }
        assert!(moving > 100);
        let ribbons: Vec<_> = bind[CURL_VERTICES..ORIGINAL_FLEX_VERTICES]
            .iter()
            .zip(&curls.vertices[CURL_VERTICES..ORIGINAL_FLEX_VERTICES])
            .collect();
        assert!(ribbons.iter().any(|(v, _)| v.position.y < 1.464));
        assert!(
            ribbons
                .iter()
                .filter(|(v, _)| v.position.y < 1.464)
                .all(|(v, bent)| {
                    head.transform_point3(v.position)
                        .abs_diff_eq(bent.position, 1e-6)
                })
        );
        assert!(ribbons.iter().any(|(v, bent)| {
            v.position.y > 1.52 && head.transform_point3(v.position).distance(bent.position) > 0.001
        }));

        use std::collections::{HashMap, HashSet};
        let position_key = |point: Vec3| {
            point
                .to_array()
                .map(|n| if n == 0.0 { 0 } else { n.to_bits() })
        };
        let static_hair: HashSet<_> = part
            .triangles
            .iter()
            .flatten()
            .map(|&index| position_key(part.vertices[index as usize].position))
            .collect();
        let mut seams = 0;
        let mut lower_seams = 0;
        let mut shared_sides = 0;
        let mut independent_sides = 0;
        let mut moved = 0;
        let mut by_position = HashMap::<_, Vec3>::new();
        for (vertex, bent) in bind[ORIGINAL_FLEX_VERTICES..]
            .iter()
            .zip(&curls.vertices[ORIGINAL_FLEX_VERTICES..])
        {
            let key = position_key(vertex.position);
            let head_attached = head.transform_point3(vertex.position);
            if static_hair.contains(&key) {
                assert!(bent.position.abs_diff_eq(head_attached, 1e-6));
                seams += 1;
                lower_seams += usize::from(vertex.position.y < 1.28);
            } else if bent.position.distance(head_attached) > 0.001 {
                moved += 1;
            }
            if let Some(alias) = by_position.insert(key, bent.position) {
                shared_sides += 1;
                independent_sides += usize::from(!alias.abs_diff_eq(bent.position, 1e-5));
            }
        }
        assert!(seams > 12 && lower_seams >= 3 && shared_sides >= 20 && moved > 50);
        assert!(independent_sides > 0);

        for _ in 0..60 {
            curls.advance(head, FRAME_SECONDS, |_| Vec3::X * 20.0);
        }
        curls.pose(head, true);
        let locks = curls.front_locks();
        assert_eq!(locks.len(), 15);
        for (group, (rest, bent)) in locks.enumerate() {
            assert!(
                rest.iter().zip(bent).any(|(before, after)| {
                    (head.transform_point3(before.position).x - after.position.x).abs() > 0.0001
                }),
                "front lock {} lacks sideways flex",
                group + 1
            );
        }

        for _ in 0..60 {
            curls.advance(head, FRAME_SECONDS, |_| Vec3::Z * 20.0);
        }
        curls.pose(head, true);
        assert!(bind.iter().zip(&curls.vertices).any(|(before, bent)| {
            bent.position
                .distance(head.transform_point3(before.position))
                > 0.003
        }));
        curls.pose(head, false);
        assert!(bind.iter().zip(&curls.vertices).all(|(before, bent)| {
            bent.position
                .abs_diff_eq(head.transform_point3(before.position), 1e-6)
        }));

        let offset = curls.pendant_offset();
        assert!(offset.length() > 0.0001);
        scene.draw(controls, &mut vec![0; 160 * 120 * 4]);
        let stars = scene
            .parts
            .iter()
            .find(|part| part.band_pendant.is_some())
            .unwrap();
        let pendant = stars.band_pendant.as_ref().unwrap();
        assert_eq!((stars.triangles.len(), pendant.triangles.len()), (13, 6));
        for &index in pendant.triangles.iter().flatten() {
            let index = index as usize;
            assert!(
                pendant.vertices[index]
                    .position
                    .abs_diff_eq(stars.vertices[index].position + offset, 1e-6)
            );
        }
    }
    use crate::{hair_rod::HEADBAND_LINK_COUNT, hair_roots::reference_roots};
    use hair::{ACCENT_HAIR_SRGB, ROOT_SRGB};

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
        #[cfg(target_os = "linux")]
        {
            controls.light_levels.sky = 0;
            controls.light_levels.sheen = 0;
        }
        let mut scene = Scene::new(240, 180, controls).unwrap();
        let mut pixels = vec![0; 240 * 180 * 4];
        let drawn = scene.draw(controls, &mut pixels);
        let hair = scene.preview_hair.as_ref().unwrap();
        assert_eq!(hair.curves.len(), roots.len());
        let mut links = 0;
        scene.ropes.as_ref().unwrap().for_each_curve(|_, points| {
            links += points.len() - 1;
        });
        let rounded_links = drawn.hair_segments;
        let max_rounded_links = links + 8 * roots.len();
        assert!((links + 3 * roots.len()..=max_rounded_links).contains(&rounded_links));
        assert!(
            (2 * (links + (6 - HEADBAND_LINK_COUNT) * roots.len())
                ..=2 * (max_rounded_links - roots.len()))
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
        let tips = &hair.translucent_tips;
        assert_eq!(
            tips.iter().filter(|(_, tip)| tip.opacity == 0.50).count(),
            3 * roots.len()
        );
        assert!(tips.iter().any(|(_, tip)| tip.color == ACCENT_HAIR_SRGB));
        assert!(tips.iter().any(|(_, tip)| tip.start_width_px > 1.0));

        #[cfg(target_os = "linux")]
        {
            use crate::sky_light::{DEFAULT_KELVIN, Key};

            let mut lit_controls = controls;
            let mut lit_pixels = pixels.clone();
            lit_controls.light_levels.sky = 5;
            scene.draw(lit_controls, &mut lit_pixels);
            assert_ne!(pixels, lit_pixels);
            let sky_only = lit_pixels.clone();
            lit_controls.light_levels.sheen = 5;
            scene.draw(lit_controls, &mut lit_pixels);
            assert_ne!(sky_only, lit_pixels);
            for key in [Key::Sunrise, Key::Kelvin(DEFAULT_KELVIN)] {
                let previous = lit_pixels.clone();
                lit_controls.light_levels.key = key;
                scene.draw(lit_controls, &mut lit_pixels);
                assert_ne!(previous, lit_pixels);
            }

            let centered_pixels = lit_pixels.clone();
            lit_controls.sun_angle = hair::SunAngle::Sweep(-1.0);
            let tilted = scene.draw(lit_controls, &mut lit_pixels);
            assert_ne!(centered_pixels, lit_pixels);
            assert_eq!(tilted.hair_segments, drawn.hair_segments);
            assert_eq!(tilted.follower_segments, drawn.follower_segments);

            let high_sun_pixels = lit_pixels.clone();
            lit_controls.sun_angle = hair::SunAngle::Sweep(1.0);
            scene.draw(lit_controls, &mut lit_pixels);
            assert_ne!(high_sun_pixels, lit_pixels);
        }

        controls.layers.guides = true;
        let both = scene.draw(controls, &mut pixels);
        assert_eq!(both.hair_segments, rounded_links);
        assert_eq!(both.follower_segments, drawn.follower_segments);
        assert_eq!(both.segments, 0);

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
    fn outline_cycle_redraws_the_cached_avatar_and_restores_the_original_frame() {
        let mut controls = Controls {
            yaw: core::f32::consts::PI,
            outline: OutlineMode::None,
            ..Controls::default()
        };
        controls.layers.hair = false;
        controls.layers.body_obstacles = false;
        let mut scene = Scene::new(240, 180, controls).unwrap();
        let mut pixels = vec![0; 240 * 180 * 4];
        scene.draw(controls, &mut pixels);
        let mut frames = vec![pixels.clone()];

        for expected in [OutlineMode::SelectiveContour, OutlineMode::SoftSilhouette] {
            controls.outline = controls.outline.next();
            assert!(controls.outline == expected);
            scene.draw(controls, &mut pixels);
            assert!(!frames.contains(&pixels), "{}", expected.label());
            frames.push(pixels.clone());
        }

        controls.outline = controls.outline.next();
        assert!(controls.outline == OutlineMode::None);
        scene.draw(controls, &mut pixels);
        assert_eq!(pixels, frames[0]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn contour_levels_refresh_the_cached_stroke_with_the_shared_skin_color() {
        use crate::outline::{MAX_CONTOUR_LEVEL, next_contour_level};

        let mut controls = Controls {
            yaw: 23_f32.to_radians(),
            ..Controls::default()
        };
        controls.layers.hair = false;
        controls.layers.body_obstacles = false;
        let mut scene = Scene::new(240, 180, controls).unwrap();
        let mut pixels = vec![0; 240 * 180 * 4];
        let mut frames = Vec::new();
        assert!(controls.outline == OutlineMode::SelectiveContour);
        assert_eq!(controls.contour_level, DEFAULT_CONTOUR_LEVEL);

        for _ in hair::contour::MIN_LEVEL..=MAX_CONTOUR_LEVEL {
            scene.draw(controls, &mut pixels);
            assert!(!frames.contains(&pixels));
            frames.push(pixels.clone());
            controls.contour_level = next_contour_level(controls.contour_level);
        }

        assert_eq!(controls.contour_level, DEFAULT_CONTOUR_LEVEL);
        scene.draw(controls, &mut pixels);
        assert_eq!(pixels, frames[0]);
        assert_eq!(
            contour_color(MAX_CONTOUR_LEVEL)
                .to_array()
                .map(|channel| (channel * 255.0).round() as u8),
            hair::SKIN_SRGB
        );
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

    #[test]
    fn body_yaw_rotates_the_simulated_pose_about_world_up() {
        let controls = Controls {
            yaw: 0.31,
            roll: 1.2,
            tilt: 0.6,
            ..Controls::default()
        };
        let body_yaw = core::f32::consts::FRAC_PI_2;
        let turning = Controls {
            body_yaw,
            ..controls
        };
        let rest_forward = world_to_avatar(controls).conjugate() * Vec3::Z;
        let turn_forward = world_to_avatar(turning).conjugate() * Vec3::Z;
        assert!(turn_forward.abs_diff_eq(Quat::from_rotation_y(body_yaw) * rest_forward, 1e-6));
        assert_eq!(turning.yaw, controls.yaw);
        assert_eq!(turning.view_orbit, controls.view_orbit);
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
