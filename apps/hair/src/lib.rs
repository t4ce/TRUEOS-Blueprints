//! Procedural back hair shared by the Hair preview and animated avatars.

pub mod contour;
mod geometry;
mod guide_followers;
mod guide_neighbors;
#[path = "../shaders/hair_hull.rs"]
mod hair_hull;
mod hair_rod;
// The standalone preview uses all three solvers and body proxies. The avatar
// driver below uses the rod and supplies its own animated body projection.
mod hair_roots;
#[allow(dead_code)]
mod hair_rope;
mod hair_spring;
mod line_visual;
mod mesh_flex;
#[allow(dead_code)]
mod obstacle;
mod tip_rounding;

use anyhow::Result;
use glam::{Mat4, Vec2, Vec3};

pub use geometry::HairVertex;
use hair_hull::{BACK_HAIR_PALETTE, HairHull, LockProfile, ROOT_INSET, lock_texture};
use hair_roots::back_hair_roots;
pub use hair_rope::PHYSICS_HZ;
use hair_rope::{FRAME_SECONDS, GuidePose, MAX_SEGMENTS, RopeGuides, blend_released_links};
pub use line_visual::{
    ACCENT_HAIR_SRGB, BackHairLines, FOLLOWER_DRIFT_HZ, HIGHLIGHT_BAND_HALF_WIDTH,
    HIGHLIGHT_PLATEAU_HALF_WIDTH, HairLine, MAX_LINE_PIECES_PER_GUIDE, ROOT_LINE_WIDTH_PX,
    SunAngle, highlight_band_strength,
};
pub use mesh_flex::ShortHairFlex;
use obstacle::HEAD_CENTER;

// The authored Back Hair slot in avatar.glb, without pulling the full avatar
// and its texture atlas into the animated avatar's binary a second time.
const HAIR_TIP_Y: f32 = 0.741_084_6;
const HAIR_ROOT_Y: f32 = 1.476_112;
const MAX_CURVE_POINTS: usize = MAX_SEGMENTS + 2;

pub const PALETTE_WIDTH: u32 = hair_hull::PALETTE_WIDTH;
pub const PALETTE_HEIGHT: u32 = hair_hull::PALETTE_HEIGHT;
/// Base face and body skin color used by EmoModel's AvatarSample_B palette.
pub const SKIN_SRGB: [u8; 3] = [218, 171, 147];
/// Opaque base color sampled at the center of the procedural locks' root.
pub const ROOT_SRGB: [u8; 3] = BACK_HAIR_PALETTE[0].1;

/// Apply the preview's neck and shoulder contact in avatar bind space.
pub fn neck_shoulder_contact(point: Vec3, clearance: f32) -> Vec3 {
    let point = obstacle::SHOULDERS.push_out(point, clearance);
    obstacle::NECK.push_out(point, clearance)
}

pub fn palette_rgba() -> Vec<u8> {
    let palette = lock_texture(&BACK_HAIR_PALETTE);
    debug_assert_eq!(
        [palette.width, palette.height],
        [PALETTE_WIDTH, PALETTE_HEIGHT]
    );
    palette.pixels.into_iter().flatten().collect()
}

#[derive(Clone)]
pub struct BackHair {
    guides: RopeGuides,
}

impl BackHair {
    /// Start the authored rod guides at the head's animated position and rotation.
    pub fn new(head_from_bind: Mat4) -> Result<Self> {
        Self::from_pose(GuidePose::from_head(head_from_bind))
    }

    /// Use the avatar body rotation for turn-driven wind and the head for attachment.
    pub fn new_with_body(head_from_bind: Mat4, body_rotation: glam::Quat) -> Result<Self> {
        Self::from_pose(GuidePose::from_head(head_from_bind).with_body_rotation(body_rotation))
    }

    fn from_pose(pose: GuidePose) -> Result<Self> {
        let (roots, base_count) = back_hair_roots(true)?;
        let guides = RopeGuides::for_head(&roots, base_count, HAIR_TIP_Y, pose);
        Ok(Self { guides })
    }

    /// Advance one 45 Hz animation frame. The body projection operates on
    /// world-space points after they have been checked against the head.
    pub fn step(
        &mut self,
        head_from_bind: Mat4,
        wind_acceleration: Vec3,
        project: impl FnMut(Vec3) -> Vec3,
    ) {
        self.step_with_elapsed(head_from_bind, wind_acceleration, FRAME_SECONDS, project);
    }

    /// Advance one solver sample over a positive, finite simulation interval.
    /// A sampled driver passes the physics interval and interpolates the solved curves.
    pub fn step_with_elapsed(
        &mut self,
        head_from_bind: Mat4,
        wind_acceleration: Vec3,
        elapsed_seconds: f32,
        project: impl FnMut(Vec3) -> Vec3,
    ) {
        self.step_sample(
            GuidePose::from_head(head_from_bind),
            wind_acceleration,
            elapsed_seconds,
            project,
        );
    }

    /// Advance one solver sample with a body orientation independent of the head.
    pub fn step_with_body(
        &mut self,
        head_from_bind: Mat4,
        body_rotation: glam::Quat,
        wind_acceleration: Vec3,
        elapsed_seconds: f32,
        project: impl FnMut(Vec3) -> Vec3,
    ) {
        self.step_sample(
            GuidePose::from_head(head_from_bind).with_body_rotation(body_rotation),
            wind_acceleration,
            elapsed_seconds,
            project,
        );
    }

    /// Advance live hair by one physics tick and return the follower sway gain.
    pub fn step_live_with_body(
        &mut self,
        head_from_bind: Mat4,
        body_rotation: glam::Quat,
        body_moving: bool,
        elapsed_seconds: f64,
        project: impl FnMut(Vec3) -> Vec3,
    ) -> f32 {
        self.step_live_with_wind(
            head_from_bind,
            body_rotation,
            body_moving,
            Vec3::ZERO,
            0.0,
            elapsed_seconds,
            project,
        )
    }

    /// Advance live hair with external world-space wind acceleration.
    /// A headband release of 1 gives the same zero fixation as an inverted head.
    pub fn step_live_with_wind(
        &mut self,
        head_from_bind: Mat4,
        body_rotation: glam::Quat,
        body_moving: bool,
        wind: Vec3,
        headband_release: f32,
        elapsed_seconds: f64,
        project: impl FnMut(Vec3) -> Vec3,
    ) -> f32 {
        let pose = GuidePose::from_head(head_from_bind)
            .with_body_rotation(body_rotation)
            .with_headband_release(headband_release);
        self.guides
            .advance_live(pose, body_moving, wind, elapsed_seconds, project);
        self.guides.follower_sway()
    }

    fn step_sample(
        &mut self,
        pose: GuidePose,
        wind_acceleration: Vec3,
        elapsed_seconds: f32,
        project: impl FnMut(Vec3) -> Vec3,
    ) {
        assert!(elapsed_seconds.is_finite() && elapsed_seconds > 0.0);
        self.guides.advance_head(
            pose,
            wind_acceleration,
            elapsed_seconds / FRAME_SECONDS,
            project,
        );
    }

    pub fn guide_count(&self) -> usize {
        self.guides.len()
    }

    /// World-space airflow from the last solved body turn.
    pub fn turn_airflow(&self) -> Vec3 {
        self.guides.turn_airflow()
    }

    /// Advance one 45 Hz baked animation frame. Body projection is prepared
    /// only when a physics sample is due.
    pub fn step_frame<Project>(
        &mut self,
        head_from_bind: Mat4,
        wind_acceleration: Vec3,
        prepare_projection: impl FnOnce() -> Project,
    ) where
        Project: FnMut(Vec3) -> Vec3,
    {
        self.guides.advance_head_frame(
            GuidePose::from_head(head_from_bind),
            wind_acceleration,
            prepare_projection,
        );
    }

    /// Advance a baked animation frame with a separate body orientation.
    pub fn step_frame_with_body<Project>(
        &mut self,
        head_from_bind: Mat4,
        body_rotation: glam::Quat,
        wind_acceleration: Vec3,
        prepare_projection: impl FnOnce() -> Project,
    ) where
        Project: FnMut(Vec3) -> Vec3,
    {
        self.guides.advance_head_frame(
            GuidePose::from_head(head_from_bind).with_body_rotation(body_rotation),
            wind_acceleration,
            prepare_projection,
        );
    }

    pub fn append_pose(&self, out: &mut Vec<HairCurve>) {
        self.guides.for_each_curve(|index, points| {
            out.push(HairCurve::new(
                index,
                points,
                self.guides.pose,
                self.guides.rest_shape(index),
            ));
        });
    }

    /// Render interpolated guide samples attached to the current head pose.
    pub fn append_frame_pose(&self, out: &mut Vec<HairCurve>) {
        let pose = self.guides.preview_pose();
        self.guides.for_each_preview_curve(|index, points| {
            out.push(HairCurve::new(
                index,
                points,
                pose,
                self.guides.rest_shape(index),
            ));
        });
    }

    /// Blend guide directions toward a full pose from `append_pose` while
    /// keeping the roots attached and preserving the lengths of the live links.
    pub fn append_loop_pose(&self, reference: &[HairCurve], blend: f32, out: &mut Vec<HairCurve>) {
        let start = out.len();
        self.append_pose(out);
        HairCurve::blend_pose_toward(&mut out[start..], reference, blend);
    }

    /// Blend the interpolated render directions toward a reference render pose.
    pub fn append_loop_frame_pose(
        &self,
        reference: &[HairCurve],
        blend: f32,
        out: &mut Vec<HairCurve>,
    ) {
        let start = out.len();
        self.append_frame_pose(out);
        HairCurve::blend_pose_toward(&mut out[start..], reference, blend);
    }
}

#[derive(Clone, Copy)]
pub struct HairCurve {
    points: [Vec3; MAX_CURVE_POINTS],
    point_count: u8,
    index: usize,
    pose: GuidePose,
    rest: [f32; 2],
}

impl HairCurve {
    fn new(index: usize, points: &[Vec3], pose: GuidePose, rest: [f32; 2]) -> Self {
        let mut curve = Self {
            points: [Vec3::ZERO; MAX_CURVE_POINTS],
            point_count: points.len() as u8,
            index,
            pose,
            rest,
        };
        curve.points[..points.len()].copy_from_slice(points);
        curve
    }

    pub fn index(&self) -> usize {
        self.index
    }

    fn blend_pose_toward(curves: &mut [Self], reference: &[Self], blend: f32) {
        if blend <= 0.0 {
            return;
        }
        debug_assert_eq!(curves.len(), reference.len());
        for (curve, target) in curves.iter_mut().zip(reference) {
            debug_assert_eq!(
                (curve.index, curve.point_count),
                (target.index, target.point_count)
            );
            let mut previous = curve.points[1];
            for i in 2..usize::from(curve.point_count) {
                let current = curve.points[i];
                let live = current - previous;
                previous = current;
                let reference_link = target.points[i] - target.points[i - 1];
                let direction = curve
                    .pose
                    .direction_to_bind(target.pose.direction_to_world(reference_link));
                let direction = live
                    .lerp(direction, blend)
                    .normalize_or(direction.normalize_or_zero());
                curve.points[i] = curve.points[i - 1] + direction * live.length();
            }
        }
    }

    /// Blend solved guide shapes in bind space and attach them to the current head pose.
    pub fn append_interpolated_pose(
        previous: &[Self],
        latest: &[Self],
        blend: f32,
        head_from_bind: Mat4,
        out: &mut Vec<Self>,
    ) {
        Self::append_blended_pose(previous, latest, blend, head_from_bind, false, out);
    }

    /// Keep the root and launch on the current head, and interpolate free
    /// links in world space between the solved samples.
    pub fn append_stabilized_interpolated_pose(
        previous: &[Self],
        latest: &[Self],
        blend: f32,
        head_from_bind: Mat4,
        out: &mut Vec<Self>,
    ) {
        Self::append_blended_pose(previous, latest, blend, head_from_bind, true, out);
    }

    fn append_blended_pose(
        previous: &[Self],
        latest: &[Self],
        blend: f32,
        head_from_bind: Mat4,
        stabilize: bool,
        out: &mut Vec<Self>,
    ) {
        debug_assert_eq!(previous.len(), latest.len());
        let pose = GuidePose::from_head(head_from_bind);
        out.extend(previous.iter().zip(latest).map(|(previous, latest)| {
            debug_assert_eq!(
                (previous.index, previous.point_count),
                (latest.index, latest.point_count)
            );
            let mut curve = *latest;
            curve.pose = pose;
            let links = 1..usize::from(curve.point_count);
            let prior = &previous.points[links.clone()];
            let current = &mut curve.points[links];
            if stabilize {
                blend_released_links(
                    current,
                    Some((prior, previous.pose.into_display_bind(pose))),
                    latest.pose.into_display_bind(pose),
                    blend,
                );
            } else {
                for (point, &start) in current.iter_mut().zip(prior) {
                    *point = start.lerp(*point, blend);
                }
            }
            curve
        }));
    }
}

pub struct HairStroke {
    pub vertices: [HairVertex; 2],
    pub width_px: u8,
}

#[derive(Default)]
pub struct BackHairMesh {
    pub vertices: Vec<HairVertex>,
    pub triangles: Vec<[u32; 3]>,
    pub strokes: Vec<HairStroke>,
    hull: HairHull,
}

impl BackHairMesh {
    /// Rebuild crossed strips and the tapered tip strokes in world space.
    /// `tip_half_width` is one screen pixel expressed in world units.
    pub fn rebuild(&mut self, curves: &[HairCurve], tip_half_width: f32) {
        std::mem::swap(&mut self.vertices, &mut self.hull.vertices);
        std::mem::swap(&mut self.triangles, &mut self.hull.triangles);
        self.hull.clear();
        self.strokes.clear();
        for curve in curves {
            let mut points = curve.points;
            let points = &mut points[..usize::from(curve.point_count)];
            let scalp_normal = (points[0] - HEAD_CENTER).normalize_or(Vec3::Z);
            points[0] -= ROOT_INSET * scalp_normal;
            let profile = LockProfile::for_guide(
                curve.index,
                HAIR_ROOT_Y,
                HAIR_ROOT_Y - HAIR_TIP_Y,
                tip_half_width,
                true,
            );
            let first_vertex = self.hull.vertices.len();
            let first_tip = self.hull.tips.len();
            self.hull.append_lock(points, scalp_normal, profile);
            for vertex in &mut self.hull.vertices[first_vertex..] {
                vertex.position = curve.pose.point_to_world(vertex.position);
                vertex.normal = curve.pose.direction_to_world(vertex.normal);
            }
            let normal = curve.pose.direction_to_world(scalp_normal);
            let stroke_vertex = |position| HairVertex {
                position: curve.pose.point_to_world(position),
                normal,
                uv: Vec2::new(0.5, profile.palette_height(position)),
            };
            for tip in &self.hull.tips[first_tip..] {
                for (index, pair) in tip.stroke_points().windows(2).enumerate() {
                    self.strokes.push(HairStroke {
                        vertices: [stroke_vertex(pair[0]), stroke_vertex(pair[1])],
                        width_px: if index < 2 { 2 } else { 1 },
                    });
                }
                for pair in tip.threads() {
                    self.strokes.push(HairStroke {
                        vertices: pair.map(stroke_vertex),
                        width_px: 1,
                    });
                }
            }
        }
        std::mem::swap(&mut self.vertices, &mut self.hull.vertices);
        std::mem::swap(&mut self.triangles, &mut self.hull.triangles);
    }
}

#[cfg(test)]
mod tests {
    use glam::Quat;

    use super::*;

    #[test]
    fn baked_frames_sample_body_contact_at_ten_hz_and_follow_the_head() {
        let mut hair = BackHair::new(Mat4::IDENTITY).unwrap();
        let mut displayed = Vec::new();
        hair.append_frame_pose(&mut displayed);
        let root = displayed[0].points[0];
        let mut previous_tip = *displayed[0].points[..usize::from(displayed[0].point_count)]
            .last()
            .unwrap();
        let mut sampled_at = Vec::new();
        let mut interpolated = 0;
        for frame in 1..=45 {
            let head = Mat4::from_rotation_translation(
                Quat::from_rotation_z(frame as f32 * 0.012),
                Vec3::Y * (frame as f32 * 0.002),
            );
            let sample_count = sampled_at.len();
            hair.step_frame(head, Vec3::X, || {
                sampled_at.push(frame);
                |point| point
            });
            displayed.clear();
            hair.append_frame_pose(&mut displayed);
            let curve = &displayed[0];
            assert!(
                curve
                    .pose
                    .point_to_world(curve.points[0])
                    .abs_diff_eq(head.transform_point3(root), 1e-6)
            );
            let tip = curve.points[usize::from(curve.point_count) - 1];
            if sample_count == sampled_at.len() && previous_tip.distance(tip) > 1e-5 {
                interpolated += 1;
            }
            previous_tip = tip;
        }
        assert_eq!(sampled_at, [5, 9, 14, 18, 23, 27, 32, 36, 41, 45]);
        assert!(interpolated > 25);
    }

    #[test]
    fn interpolated_slow_samples_follow_the_current_head() {
        let mut hair = BackHair::new(Mat4::IDENTITY).unwrap();
        let mut previous = Vec::new();
        hair.append_pose(&mut previous);
        let sampled_head = Mat4::from_rotation_z(0.5);
        hair.step_with_elapsed(sampled_head, Vec3::X, 0.1, |point| point);
        let mut latest = Vec::new();
        hair.append_pose(&mut latest);

        let head =
            Mat4::from_rotation_translation(Quat::from_rotation_z(0.2), Vec3::new(0.02, 0.04, 0.1));
        let mut displayed = Vec::new();
        for blend in [0.0, 0.5, 1.0] {
            displayed.clear();
            HairCurve::append_interpolated_pose(&previous, &latest, blend, head, &mut displayed);
            assert_eq!(displayed.len(), hair.guide_count());
            for ((curve, previous), latest) in displayed.iter().zip(&previous).zip(&latest) {
                let root = previous.points[0];
                let end = usize::from(curve.point_count) - 1;
                assert!(
                    curve
                        .pose
                        .point_to_world(curve.points[0])
                        .abs_diff_eq(head.transform_point3(root), 1e-6)
                );
                let tip = previous.points[end].lerp(latest.points[end], blend);
                assert!(curve.points[end].is_finite() && curve.points[end].abs_diff_eq(tip, 1e-6));
            }
        }
    }

    #[test]
    fn stabilized_live_samples_keep_the_launch_attached_and_blend_free_tips_in_world() {
        let mut hair = BackHair::new(Mat4::IDENTITY).unwrap();
        let mut previous = Vec::new();
        hair.append_pose(&mut previous);
        let sampled_head = Mat4::from_rotation_translation(
            Quat::from_rotation_y(0.5),
            Vec3::new(0.02, -0.02, 0.06),
        );
        hair.step_with_elapsed(sampled_head, Vec3::X, 0.1, |point| point);
        let mut latest = Vec::new();
        hair.append_pose(&mut latest);

        let head = Mat4::from_rotation_translation(
            Quat::from_rotation_z(0.2),
            Vec3::new(-0.04, 0.02, 0.1),
        );
        let mut displayed = Vec::new();
        for blend in [0.0, 0.4, 1.0] {
            displayed.clear();
            HairCurve::append_stabilized_interpolated_pose(
                &previous,
                &latest,
                blend,
                head,
                &mut displayed,
            );
            assert_eq!(displayed.len(), hair.guide_count());
            for ((curve, previous), latest) in displayed.iter().zip(&previous).zip(&latest) {
                let end = usize::from(curve.point_count) - 1;
                for knot in 0..=1 {
                    let attached = head.transform_point3(latest.points[knot]);
                    assert!(
                        curve
                            .pose
                            .point_to_world(curve.points[knot])
                            .abs_diff_eq(attached, 1e-6)
                    );
                }
                let previous_tip = previous.pose.point_to_world(previous.points[end]);
                let latest_tip = latest.pose.point_to_world(latest.points[end]);
                assert!(
                    curve
                        .pose
                        .point_to_world(curve.points[end])
                        .abs_diff_eq(previous_tip.lerp(latest_tip, blend), 1e-6)
                );
            }
        }

        let mut accepted = Vec::new();
        HairCurve::append_stabilized_interpolated_pose(
            &displayed,
            &latest,
            0.0,
            head,
            &mut accepted,
        );
        for (before, after) in displayed.iter().zip(&accepted) {
            assert!(
                before
                    .points
                    .iter()
                    .zip(after.points)
                    .all(|(a, b)| a.abs_diff_eq(b, 1e-6))
            );
        }
    }

    #[test]
    fn animated_roots_attach_to_the_head_and_emit_the_complete_render() {
        let mut hair = BackHair::new(Mat4::IDENTITY).unwrap();
        let head_from_bind = Mat4::from_rotation_translation(
            Quat::from_rotation_z(0.35),
            Vec3::new(0.08, 0.04, -0.02),
        );
        let mut projections = 0;
        for _ in 0..16 {
            hair.step(head_from_bind, Vec3::X, |point| {
                projections += 1;
                point
            });
        }
        assert!(projections > 0);
        let mut curves = Vec::new();
        hair.append_pose(&mut curves);
        let (roots, _) = back_hair_roots(true).unwrap();
        assert_eq!(curves.len(), 225);
        assert_eq!(
            curves.iter().map(|curve| curve.point_count as usize).max(),
            Some(MAX_CURVE_POINTS)
        );
        for (index, (curve, root)) in curves.iter().zip(roots).enumerate() {
            assert_eq!(curve.index(), index);
            assert!(
                curve
                    .pose
                    .point_to_world(curve.points[0])
                    .distance(head_from_bind.transform_point3(root))
                    < 1e-6
            );
        }

        let mut mesh = BackHairMesh::default();
        mesh.rebuild(&curves, 0.002);
        assert_eq!(mesh.strokes.len(), 1_238);
        let strip_triangles: usize = curves
            .iter()
            .map(|curve| 4 * (usize::from(curve.point_count) - 3))
            .sum();
        assert_eq!(mesh.triangles.len(), strip_triangles);
        assert!(
            mesh.vertices
                .iter()
                .all(|vertex| vertex.position.is_finite() && vertex.uv.is_finite())
        );
        let palette = palette_rgba();
        assert_eq!(
            palette.len(),
            PALETTE_WIDTH as usize * PALETTE_HEIGHT as usize * 4
        );
        let root_center = (PALETTE_WIDTH as usize / 2) * 4;
        assert_eq!(palette[root_center..root_center + 3], ROOT_SRGB);
        assert_eq!(palette[root_center + 3], 255);
    }
}
