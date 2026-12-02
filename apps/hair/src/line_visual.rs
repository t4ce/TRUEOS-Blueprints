use glam::{Mat4, Vec3};

use crate::{
    HairCurve, ROOT_SRGB,
    guide_followers::{FOLLOWERS_PER_GUIDE, follower_mix, for_each_follower_line},
    guide_neighbors::{GuideNeighbors, is_accent_guide},
    hair_roots::AnchorSurface,
    hair_rope::{MAX_SEGMENTS, rod_rest_units},
    obstacle::{BODY_OBSTACLES, Ellipsoid, HAIR_CLEARANCE, HEAD, preview_body_contact},
    tip_rounding::{
        RootRounding, StrandPoint, for_each_rounded_span, shoulder_fillet, smooth_root_knots,
    },
};

pub const ROOT_LINE_WIDTH_PX: f32 = 3.0;
pub const FOLLOWER_DRIFT_HZ: f32 = 0.55;
// Anchored followers can add two chords from the scalp to their staggered starts.
pub const MAX_LINE_PIECES_PER_GUIDE: usize =
    (MAX_SEGMENTS + 1 + 6) * (1 + FOLLOWERS_PER_GUIDE) + 2 * FOLLOWERS_PER_GUIDE;
// Representative lit midtone sampled from the authored side locks.
pub const ACCENT_HAIR_SRGB: [u8; 3] = [92, 78, 111];
pub const HIGHLIGHT_BAND_HALF_WIDTH: f32 = 0.04;
pub const HIGHLIGHT_PLATEAU_HALF_WIDTH: f32 = HIGHLIGHT_BAND_HALF_WIDTH * (2.0 / 3.0);
const HIGHLIGHT_FADE_WIDTH: f32 = HIGHLIGHT_BAND_HALF_WIDTH - HIGHLIGHT_PLATEAU_HALF_WIDTH;

const TAPER_START: f32 = 0.5;
const ROOT_TAPER_LINKS: f32 = 4.0;
const ROOT_TAPER_MAX_PROGRESS: f32 = 0.55;
const DARK_ROOT_LINKS: usize = 1;
const TIP_ALPHA_LINKS: usize = 5;
const PENULTIMATE_TIP_ALPHA: f32 = 0.66;
const FINAL_TIP_ALPHA: f32 = 0.50;
const HIGHLIGHT_CENTER: f32 = 0.567;
const HIGHLIGHT_CURVE: f32 = 0.025;
const HIGHLIGHT_ALIGNMENT: f32 = 0.75;
const MAX_HIGHLIGHT_ALIGNMENT: f32 = 0.10;
const SUN_HEIGHT_RANGE: f32 = 0.04;
const SUN_TILT_RANGE: f32 = 0.065 * (2.0 / 3.0);
const SUN_ANGLES: [[f32; 2]; 5] = [
    [0.0, 0.0],
    [-SUN_HEIGHT_RANGE, 0.0],
    [0.0, SUN_TILT_RANGE],
    [SUN_HEIGHT_RANGE, 0.0],
    [0.0, -SUN_TILT_RANGE],
];

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SunAngle {
    Preset(u8),
    /// Position along the sweep from high and counterclockwise to low and clockwise.
    Sweep(f32),
}

/// A strand span and its optional curvature sample. Clamp widths to 1–3 px
/// after interpolating them along the span.
#[derive(Clone, Copy)]
pub struct HairLine {
    pub start: Vec3,
    pub end: Vec3,
    pub midpoint: Option<Vec3>,
    pub start_width_px: f32,
    pub end_width_px: f32,
    pub midpoint_width_px: f32,
    pub color: [u8; 3],
    pub opacity: f32,
    /// Rest-length offsets from the highlight center at the start, midpoint,
    /// and end. Interpolate the offset to locate the band within each span.
    pub highlight_offset: [f32; 3],
    /// Where the dark root starts fading, in the same coordinates as the band.
    pub root_fade_start: f32,
}

#[derive(Default)]
pub struct BackHairLines {
    pub strokes: Vec<HairLine>,
    roots: Vec<Vec3>,
    neighbors: Option<GuideNeighbors>,
    anchor_surface: Option<AnchorSurface>,
    follower_roots: Vec<[Option<FollowerRoot>; FOLLOWERS_PER_GUIDE]>,
}

#[derive(Clone, Copy)]
struct FollowerRoot {
    position: Vec3,
    mix: f32,
}

impl BackHairLines {
    /// Begin follower lines on the authored scalp surface and extend them to
    /// their staggered positions along the solved guides.
    pub fn with_scalp_followers() -> anyhow::Result<Self> {
        Ok(Self {
            anchor_surface: Some(AnchorSurface::load()?),
            ..Self::default()
        })
    }

    /// Build the display strokes in world space from a complete guide pose.
    /// A retained animation may sample one family per stride to fit its mesh budget.
    pub fn rebuild(&mut self, curves: &[HairCurve], phase: f32, stride: usize) {
        self.rebuild_world(curves, phase, stride, None, 1.0, |_| false);
    }

    /// Build live world-space strokes. The caller checks shoulder fillets
    /// against the same posed body that the guides collide with.
    pub fn rebuild_live(
        &mut self,
        curves: &[HairCurve],
        phase: f32,
        sun_angle: SunAngle,
        follower_sway: f32,
        shoulder_contact: impl Fn([Vec3; 4]) -> bool,
    ) {
        self.rebuild_world(
            curves,
            phase,
            1,
            Some(sun_angle),
            follower_sway,
            shoulder_contact,
        );
    }

    fn rebuild_world(
        &mut self,
        curves: &[HairCurve],
        phase: f32,
        stride: usize,
        sun_angle: Option<SunAngle>,
        follower_sway: f32,
        shoulder_contact: impl Fn([Vec3; 4]) -> bool,
    ) {
        self.rebuild_from(
            curves.len(),
            |index| {
                let curve = &curves[index];
                &curve.points[..usize::from(curve.point_count)]
            },
            |index| curves[index].rest,
            |index, point| curves[index].pose.point_to_world(point.position),
            phase,
            follower_sway,
            stride,
            sun_angle,
            shoulder_contact,
        );
    }

    /// Build the same line geometry in preview coordinates and report the guide
    /// and follower segment counts. Supply each guide's bind-space launch
    /// height and total rest length so the band follows the authored cut.
    pub fn rebuild_preview<'a>(
        &mut self,
        guide_count: usize,
        points_at: impl Fn(usize) -> &'a [Vec3],
        rest_at: impl Fn(usize) -> [f32; 2],
        phase: f32,
        sun_angle: SunAngle,
        follower_sway: f32,
        head_from_bind: Option<Mat4>,
    ) -> [usize; 2] {
        let head = head_from_bind.map_or(HEAD, |pose| HEAD.at(pose.transform_point3(HEAD.center)));
        self.rebuild_from(
            guide_count,
            points_at,
            rest_at,
            |_, point| {
                let position = head_from_bind
                    .map_or(point.position, |pose| pose.transform_point3(point.position));
                if point.progress == 0.0 {
                    // The authored root and launch join intentionally thread
                    // through the head. All moving samples stay outside.
                    position
                } else {
                    preview_body_contact(head.push_out(position, HAIR_CLEARANCE))
                }
            },
            phase,
            follower_sway,
            1,
            Some(sun_angle),
            |points| preview_shoulder_contact(head, points),
        )
    }

    fn rebuild_from<'a>(
        &mut self,
        guide_count: usize,
        points_at: impl Fn(usize) -> &'a [Vec3],
        rest_at: impl Fn(usize) -> [f32; 2],
        project: impl Fn(usize, StrandPoint) -> Vec3,
        phase: f32,
        follower_sway: f32,
        stride: usize,
        sun_angle: Option<SunAngle>,
        shoulder_contact: impl Fn([Vec3; 4]) -> bool,
    ) -> [usize; 2] {
        self.strokes.clear();
        if guide_count == 0 {
            return [0, 0];
        }
        if self.roots.len() != guide_count
            || self
                .roots
                .iter()
                .enumerate()
                .any(|(i, root)| *root != points_at(i)[0])
        {
            self.roots.clear();
            self.roots.extend((0..guide_count).map(|i| points_at(i)[0]));
            let neighbors = GuideNeighbors::new(&self.roots);
            if let Some(surface) = &self.anchor_surface {
                // Cache bind-space roots so their placement follows the head pose.
                self.follower_roots = self
                    .roots
                    .iter()
                    .enumerate()
                    .map(|(index, root)| {
                        let nearest = neighbors.for_guide(index);
                        std::array::from_fn(|rank| {
                            nearest[rank].map(|neighbor| {
                                let mix = follower_mix(index, rank);
                                let position =
                                    surface.closest_point(root.lerp(self.roots[neighbor], mix));
                                FollowerRoot { position, mix }
                            })
                        })
                    })
                    .collect();
            }
            self.neighbors = Some(neighbors);
        }
        let neighbors = self.neighbors.as_ref().unwrap();
        let half_width = self
            .roots
            .iter()
            .map(|root| root.x.abs())
            .fold(0.0_f32, f32::max);
        let band = sun_angle.map(|angle| {
            let height = (0..guide_count)
                .map(|index| bind_highlight_height(rest_at(index)))
                .sum::<f32>()
                / guide_count as f32;
            (angle, height)
        });
        let stride = stride.max(1);
        let mut counts = [0, 0];
        let mut strand = [StrandPoint::default(); MAX_SEGMENTS + 2];
        for (chunk, first) in (0..guide_count).step_by(stride).enumerate() {
            let index = first + chunk % stride.min(guide_count - first);
            let points = points_at(index);
            let highlight_center = band.map(|(angle, height)| {
                let lateral = points[0].x / half_width.max(f32::EPSILON);
                highlight_center(angle, lateral) + highlight_alignment(rest_at(index), height)
            });
            let color = if is_accent_guide(index) {
                ACCENT_HAIR_SRGB
            } else {
                ROOT_SRGB
            };
            let rod_segments = points.len() - 2;
            let rest_scale = rod_rest_units(rod_segments, rod_segments).recip();
            let root_fade_start = highlight_center.map_or(0.0, |center| {
                rod_rest_units(DARK_ROOT_LINKS.min(rod_segments), rod_segments) * rest_scale
                    - center
            });
            let split_start = rod_rest_units(rod_segments - 2, rod_segments) * rest_scale;
            let taper_scale = (ROOT_TAPER_LINKS * rest_scale)
                .min(ROOT_TAPER_MAX_PROGRESS)
                .min(split_start - TAPER_START)
                .recip();
            let width = |progress: f32| {
                ROOT_LINE_WIDTH_PX
                    - (ROOT_LINE_WIDTH_PX - 1.0) * (progress - TAPER_START) * taper_scale
            };
            let mut draw_strand =
                |points: &mut [StrandPoint], root, extension: Option<[Vec3; 2]>| {
                    smooth_root_knots(points, root);
                    let first = self.strokes.len() + usize::from(extension.is_some());
                    let mut emit =
                        |from: StrandPoint, to: StrandPoint, mid: Option<StrandPoint>, tip_link| {
                            let midpoint_progress =
                                mid.map_or((from.progress + to.progress) * 0.5, |p| p.progress);
                            self.strokes.push(HairLine {
                                start: project(index, from),
                                end: project(index, to),
                                midpoint: mid.map(|point| project(index, point)),
                                start_width_px: width(from.progress),
                                end_width_px: width(to.progress),
                                midpoint_width_px: width(midpoint_progress),
                                color,
                                opacity: tip_opacity(tip_link),
                                highlight_offset: highlight_center.map_or([1.0; 3], |center| {
                                    [
                                        from.progress - center,
                                        midpoint_progress - center,
                                        to.progress - center,
                                    ]
                                }),
                                root_fade_start,
                            });
                        };
                    let extension_pieces = if let Some([scalp, launch]) = extension {
                        let at_root = |position| StrandPoint {
                            position,
                            progress: 0.0,
                        };
                        emit(
                            at_root(scalp),
                            points[0],
                            Some(at_root(launch)),
                            TIP_ALPHA_LINKS,
                        );
                        2
                    } else {
                        0
                    };
                    let pieces = extension_pieces + for_each_rounded_span(points, root, emit);
                    pieces
                        + if sun_angle.is_some() {
                            round_shoulder_contact(&mut self.strokes, first, &shoulder_contact)
                        } else {
                            0
                        }
                };

            for (knot, (&position, vertex)) in points.iter().zip(&mut strand).enumerate() {
                *vertex = StrandPoint {
                    position,
                    progress: rod_rest_units(knot.saturating_sub(1), rod_segments) * rest_scale,
                };
            }
            counts[0] += draw_strand(
                &mut strand[..points.len()],
                RootRounding::Launch {
                    fade_links: TIP_ALPHA_LINKS,
                },
                None,
            );
            for (rank, neighbor) in neighbors.for_guide(index).into_iter().enumerate() {
                if let Some(neighbor) = neighbor {
                    let neighbor = points_at(neighbor);
                    let mut count = 0;
                    for_each_follower_line(
                        index,
                        rank,
                        points,
                        neighbor,
                        phase,
                        follower_sway,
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
                    if count > 0 {
                        let extension = self
                            .follower_roots
                            .get(index)
                            .and_then(|roots| roots[rank])
                            .map(|root| [root.position, points[1].lerp(neighbor[1], root.mix)]);
                        counts[1] +=
                            draw_strand(&mut strand[..count], RootRounding::Follower, extension);
                    }
                }
            }
        }
        counts
    }
}

/// Sample the highlight from the signed distance to its center along a strand.
#[inline]
pub fn highlight_band_strength(offset: f32) -> f32 {
    let distance = offset.abs();
    if distance <= HIGHLIGHT_PLATEAU_HALF_WIDTH {
        1.0
    } else {
        ((HIGHLIGHT_BAND_HALF_WIDTH - distance) / HIGHLIGHT_FADE_WIDTH).clamp(0.0, 1.0)
    }
}

fn highlight_center(angle: SunAngle, lateral: f32) -> f32 {
    let [height, tilt] = match angle {
        SunAngle::Preset(index) => SUN_ANGLES
            .get(usize::from(index))
            .copied()
            .unwrap_or_default(),
        SunAngle::Sweep(position) => {
            let position = position.clamp(-1.0, 1.0);
            [SUN_HEIGHT_RANGE * position, SUN_TILT_RANGE * position]
        }
    };
    HIGHLIGHT_CENTER + height + lateral * (tilt + HIGHLIGHT_CURVE * lateral)
}

fn bind_highlight_height([launch_height, rest_length]: [f32; 2]) -> f32 {
    launch_height - HIGHLIGHT_CENTER * rest_length
}

fn highlight_alignment(rest: [f32; 2], band_height: f32) -> f32 {
    // Move the band farther down shorter or higher guides to keep the
    // attachment layers from creating separate bands at rest.
    (HIGHLIGHT_ALIGNMENT * (bind_highlight_height(rest) - band_height) / rest[1])
        .clamp(-MAX_HIGHLIGHT_ALIGNMENT, MAX_HIGHLIGHT_ALIGNMENT)
}

fn preview_shoulder_contact(head: Ellipsoid, [joint, entry, center, exit]: [Vec3; 4]) -> bool {
    const EDGE_MARGIN: f32 = HAIR_CLEARANCE + 0.012;
    if !(1.12..=1.29).contains(&joint.y) {
        return false;
    }
    let near_shoulder = [2, 3, 5, 8].into_iter().any(|index| {
        let shape = BODY_OBSTACLES[index];
        ((joint - shape.center) / (shape.radii + EDGE_MARGIN)).length_squared() <= 1.0
    });
    // Use only the part of the solver clearance where the two arcs remain clear.
    near_shoulder
        && !BODY_OBSTACLES
            .iter()
            .chain([&head])
            .any(|shape| shape.intersects(entry, center) || shape.intersects(center, exit))
}

fn round_shoulder_contact(
    strokes: &mut Vec<HairLine>,
    first: usize,
    contact: impl Fn([Vec3; 4]) -> bool,
) -> usize {
    let mut selected = None;
    let mut strongest = 0.0005_f32.powi(2);
    let mut consider = |index, inside_span, before, joint: Vec3, after| {
        let Some([entry, center, exit]) = shoulder_fillet(before, joint, after) else {
            return;
        };
        let bend = center.distance_squared(joint);
        if bend <= strongest || !contact([joint, entry, center, exit]) {
            return;
        }
        strongest = bend;
        selected = Some((index, inside_span, [entry, center, exit]));
    };
    for index in first..strokes.len() {
        let line = &strokes[index];
        if let Some(midpoint) = line.midpoint {
            consider(index, true, line.start, midpoint, line.end);
        }
        if let Some(next) = strokes.get(index + 1).filter(|next| next.start == line.end) {
            consider(
                index,
                false,
                line.midpoint.unwrap_or(line.start),
                line.end,
                next.midpoint.unwrap_or(next.end),
            );
        }
    }
    let Some((index, inside_span, [entry, center, exit])) = selected else {
        return 0;
    };
    let line = strokes[index];
    let (incoming, outgoing) = if inside_span {
        let midpoint = line.midpoint.unwrap();
        let [start, middle, end] = line.highlight_offset;
        (
            HairLine {
                end: midpoint,
                end_width_px: line.midpoint_width_px,
                midpoint: None,
                highlight_offset: [start, start.midpoint(middle), middle],
                ..line
            },
            HairLine {
                start: midpoint,
                start_width_px: line.midpoint_width_px,
                midpoint: None,
                highlight_offset: [middle, middle.midpoint(end), end],
                ..line
            },
        )
    } else {
        (line, strokes[index + 1])
    };
    let joint = incoming.end;
    let before = incoming.midpoint.unwrap_or(incoming.start);
    let after = outgoing.midpoint.unwrap_or(outgoing.end);
    let incoming_width = incoming
        .midpoint
        .map_or(incoming.start_width_px, |_| incoming.midpoint_width_px);
    let outgoing_width = outgoing
        .midpoint
        .map_or(outgoing.end_width_px, |_| outgoing.midpoint_width_px);
    let enter = entry.distance(joint) / before.distance(joint);
    let leave = exit.distance(joint) / after.distance(joint);
    let entry_width = incoming.end_width_px + (incoming_width - incoming.end_width_px) * enter;
    let exit_width = outgoing.start_width_px + (outgoing_width - outgoing.start_width_px) * leave;
    let [start, middle_in, joint_in] = incoming.highlight_offset;
    let [joint_out, middle_out, end] = outgoing.highlight_offset;
    let offset_before = incoming.midpoint.map_or(start, |_| middle_in);
    let offset_after = outgoing.midpoint.map_or(end, |_| middle_out);
    let entry_offset = joint_in + (offset_before - joint_in) * enter;
    let exit_offset = joint_out + (offset_after - joint_out) * leave;
    let replaced = if inside_span { 1 } else { 2 };
    strokes.splice(
        index..index + replaced,
        [
            HairLine {
                end: entry,
                end_width_px: entry_width,
                highlight_offset: [
                    start,
                    incoming
                        .midpoint
                        .map_or(start.midpoint(entry_offset), |_| middle_in),
                    entry_offset,
                ],
                ..incoming
            },
            HairLine {
                start: entry,
                end: center,
                midpoint: None,
                start_width_px: entry_width,
                highlight_offset: [entry_offset, entry_offset.midpoint(joint_in), joint_in],
                ..incoming
            },
            HairLine {
                start: center,
                end: exit,
                midpoint: None,
                end_width_px: exit_width,
                highlight_offset: [joint_out, joint_out.midpoint(exit_offset), exit_offset],
                ..outgoing
            },
            HairLine {
                start: exit,
                start_width_px: exit_width,
                highlight_offset: [
                    exit_offset,
                    outgoing
                        .midpoint
                        .map_or(exit_offset.midpoint(end), |_| middle_out),
                    end,
                ],
                ..outgoing
            },
        ],
    );
    2
}

fn tip_opacity(links_from_tip: usize) -> f32 {
    if links_from_tip >= TIP_ALPHA_LINKS {
        1.0
    } else if links_from_tip == 0 {
        FINAL_TIP_ALPHA
    } else {
        let progress = (links_from_tip - 1) as f32 / (TIP_ALPHA_LINKS - 1) as f32;
        PENULTIMATE_TIP_ALPHA + (1.0 - PENULTIMATE_TIP_ALPHA) * progress
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BackHair, HairCurve};
    use glam::Mat4;

    #[test]
    fn sun_sweep_preserves_vertical_travel_with_less_tilt() {
        for direction in [-1.0, 1.0] {
            let sun = SunAngle::Sweep(direction);
            let center = highlight_center(sun, 0.0);
            assert!((center - HIGHLIGHT_CENTER - direction * 0.04).abs() < 1.0e-6);
            let right = highlight_center(sun, 1.0);
            let left = highlight_center(sun, -1.0);
            assert!((right - left - direction * 2.0 * 0.065 * (2.0 / 3.0)).abs() < 1.0e-6);
        }
    }

    #[test]
    fn highlight_alignment_brings_short_and_long_attachment_layers_together() {
        let side = [1.39, 0.46];
        let middle = [1.35, 0.60];
        let side_height = bind_highlight_height(side);
        let middle_height = bind_highlight_height(middle);
        let band_height = (side_height + middle_height) * 0.5;
        let side_offset = highlight_alignment(side, band_height);
        let middle_offset = highlight_alignment(middle, band_height);

        assert!(side_offset > 0.0 && middle_offset < 0.0);
        let corrected_side = side_height - side_offset * side[1];
        let corrected_middle = middle_height - middle_offset * middle[1];
        assert!(corrected_side > corrected_middle);
        assert!(corrected_side - corrected_middle < (side_height - middle_height) * 0.4);
    }

    #[test]
    fn all_native_guide_families_emit_the_settled_strokes() {
        let hair = BackHair::new(Mat4::IDENTITY).unwrap();
        let mut pose: Vec<HairCurve> = Vec::new();
        hair.append_pose(&mut pose);
        let mut lines = BackHairLines::default();
        lines.rebuild(&pose, 0.0, 1);
        let full = lines.strokes.len();
        assert_eq!(
            lines
                .strokes
                .iter()
                .filter(|line| line.opacity == FINAL_TIP_ALPHA)
                .count(),
            3 * hair.guide_count(),
        );
        assert!(
            lines
                .strokes
                .iter()
                .all(|line| line.start.is_finite() && line.end.is_finite())
        );
        for color in [ROOT_SRGB, ACCENT_HAIR_SRGB] {
            assert!(
                lines
                    .strokes
                    .iter()
                    .any(|line| line.color == color && line.opacity == 1.0)
            );
        }
        lines.rebuild(&pose, 0.0, 8);
        assert!(lines.strokes.len() < full);
        assert!(
            lines
                .strokes
                .iter()
                .any(|line| line.color == ACCENT_HAIR_SRGB)
        );
    }

    #[test]
    fn scalp_followers_extend_the_existing_strands_from_the_posed_surface() {
        let head = Mat4::from_rotation_translation(
            glam::Quat::from_rotation_z(0.35),
            Vec3::new(0.08, 0.04, -0.02),
        );
        let hair = BackHair::new(head).unwrap();
        let mut pose = Vec::new();
        hair.append_pose(&mut pose);
        let mut baseline = BackHairLines::default();
        let mut anchored = BackHairLines::with_scalp_followers().unwrap();
        for lines in [&mut baseline, &mut anchored] {
            lines.rebuild_live(&pose, 0.0, SunAngle::Preset(0), 1.0, |_| false);
        }

        let surface = AnchorSurface::load().unwrap();
        let to_bind = head.inverse();
        let mut attached = 0;
        let at_tip = |line: &HairLine| line.opacity == FINAL_TIP_ALPHA;
        for (index, (original, extended)) in baseline
            .strokes
            .split_inclusive(at_tip)
            .zip(anchored.strokes.split_inclusive(at_tip))
            .enumerate()
        {
            let added = usize::from(index % (1 + FOLLOWERS_PER_GUIDE) != 0);
            assert_eq!(extended.len(), original.len() + added);
            if added == 1 {
                let extension = extended[0];
                let root = to_bind.transform_point3(extension.start);
                assert!(root.abs_diff_eq(surface.closest_point(root), 1e-6));
                assert_eq!(extension.end, original[0].start);
                assert!(extension.midpoint.is_some());
                attached += 1;
            }
            for (before, after) in original.iter().zip(&extended[added..]) {
                assert_eq!(
                    (before.start, before.midpoint, before.end),
                    (after.start, after.midpoint, after.end)
                );
            }
        }
        assert_eq!(attached, hair.guide_count() * FOLLOWERS_PER_GUIDE);
    }

    #[test]
    fn the_final_five_links_fade_to_half_opacity() {
        for (link, expected) in [0.50, 0.66, 0.745, 0.83, 0.915].into_iter().enumerate() {
            assert!((tip_opacity(link) - expected).abs() < 1.0e-6);
        }
        assert_eq!(tip_opacity(5), 1.0);
    }

    #[test]
    fn shoulder_contact_rounding_softens_the_joint_and_clears_the_body() {
        let joint = Vec3::new(0.238, 1.265, 0.069);
        let before = joint + Vec3::new(0.0, 0.067, 0.001);
        let after = joint + Vec3::new(0.0, -0.050, 0.067);
        let line = |start, end, opacity| HairLine {
            start,
            end,
            midpoint: None,
            start_width_px: 2.0,
            end_width_px: 2.0,
            midpoint_width_px: 2.0,
            color: ROOT_SRGB,
            opacity,
            highlight_offset: [1.0; 3],
            root_fade_start: 0.0,
        };
        let corner_dot = (joint - before)
            .normalize()
            .dot((after - joint).normalize());
        let mut strokes = vec![line(before, joint, 1.0), line(joint, after, 0.915)];
        assert_eq!(
            round_shoulder_contact(&mut strokes, 0, |points| preview_shoulder_contact(
                HEAD, points
            )),
            2
        );
        assert_eq!(strokes[0].start, before);
        assert_eq!(strokes[3].end, after);
        assert!(
            strokes
                .iter()
                .all(|line| line.start != joint && line.end != joint)
        );
        assert_eq!(strokes[1].opacity, 1.0);
        assert_eq!(strokes[2].opacity, 0.915);
        for pair in strokes.windows(2) {
            assert_eq!(pair[0].end, pair[1].start);
            let incoming = (pair[0].end - pair[0].start).normalize();
            let outgoing = (pair[1].end - pair[1].start).normalize();
            assert!(incoming.dot(outgoing) > corner_dot + 0.15);
        }
        for line in &strokes[1..3] {
            assert!(
                !BODY_OBSTACLES
                    .iter()
                    .any(|shape| shape.intersects(line.start, line.end))
            );
        }

        let near_surface = Vec3::new(0.238, 1.279, 0.011);
        let mut unsafe_cut = vec![
            line(
                near_surface + Vec3::new(0.0, -0.020, -0.067),
                near_surface,
                1.0,
            ),
            line(
                near_surface,
                near_surface + Vec3::new(0.0, -0.020, 0.067),
                1.0,
            ),
        ];
        assert_eq!(
            round_shoulder_contact(&mut unsafe_cut, 0, |points| preview_shoulder_contact(
                HEAD, points
            )),
            0
        );
        assert_eq!(unsafe_cut[0].end, near_surface);

        // An outer strand from the rear-view preview: contact pushed its
        // existing render midpoint sideways into the visible shoulder corner.
        let mut strokes = vec![HairLine {
            midpoint: Some(Vec3::new(-0.13679, 1.21425, 0.08467)),
            highlight_offset: [-0.15, -0.03, 0.05],
            ..line(
                Vec3::new(-0.10512, 1.25345, 0.07317),
                Vec3::new(-0.12878, 1.17714, 0.07817),
                1.0,
            )
        }];
        assert_eq!(
            round_shoulder_contact(&mut strokes, 0, |points| preview_shoulder_contact(
                HEAD, points
            )),
            2
        );
        assert_eq!(strokes.len(), 4);
        assert_eq!(strokes[0].highlight_offset[0], -0.15);
        assert_eq!(strokes[1].highlight_offset[2], -0.03);
        assert_eq!(strokes[3].highlight_offset[2], 0.05);
        for pair in strokes.windows(2) {
            assert_eq!(pair[0].highlight_offset[2], pair[1].highlight_offset[0]);
            assert!(pair[0].highlight_offset[0] < pair[0].highlight_offset[2]);
        }
    }

    #[test]
    fn preview_contact_clears_blended_strands_and_preserves_scalp_launch() {
        use crate::obstacle::BODY_OBSTACLES;

        let root = Vec3::new(0.0, 1.45, 0.09);
        let launch = Vec3::new(0.0, 1.315, 0.09);
        let left = Vec3::new(-0.11, 1.115, 0.09);
        let right = Vec3::new(0.11, 1.115, 0.09);
        let blended = left.lerp(right, 0.5);
        let torso = BODY_OBSTACLES[2];
        assert!(!torso.contains(left) && !torso.contains(right) && torso.contains(blended));

        let guide = [
            root,
            launch,
            Vec3::new(0.0, 1.24, 0.09),
            blended,
            Vec3::new(0.0, 0.95, 0.10),
            Vec3::new(0.0, 0.81, 0.14),
            Vec3::new(0.0, 0.74, 0.16),
        ];
        let neighbor = guide.map(|point| point + 0.01 * Vec3::X);
        let curves = [guide, neighbor];
        let mut lines = BackHairLines::default();
        let counts = lines.rebuild_preview(
            curves.len(),
            |index| &curves[index],
            |index| [curves[index][1].y, 0.5],
            0.0,
            SunAngle::Preset(0),
            1.0,
            None,
        );

        assert!(counts[1] > 0);
        assert_eq!(lines.strokes[0].start, root);
        assert_eq!(lines.strokes[0].end, launch);
        let original = lines.strokes[0];
        // This guide has four rest-length units, with one in the dark root.
        assert!((original.highlight_offset[0] - original.root_fade_start + 0.25).abs() < 1e-6);
        lines.rebuild_preview(
            curves.len(),
            |index| &curves[index],
            |index| [curves[index][1].y, 0.5],
            0.0,
            SunAngle::Sweep(1.0),
            1.0,
            None,
        );
        let tilted = lines.strokes[0];
        assert_ne!(tilted.highlight_offset, original.highlight_offset);
        assert!((tilted.highlight_offset[0] - tilted.root_fade_start + 0.25).abs() < 1e-6);
        for line in lines.strokes {
            for point in [line.start, line.end].into_iter().chain(line.midpoint) {
                assert!(!torso.contains(point));
            }
        }
    }

    #[test]
    fn preview_spin_reduces_contact_crossings() {
        use crate::{
            hair_roots::back_hair_roots,
            hair_rope::{FRAME_SECONDS, HairMotion, RodTuning, RopeGuides},
            obstacle::BODY_OBSTACLES,
        };
        use glam::Quat;

        let (roots, base_count) = back_hair_roots(true).unwrap();
        let initial = Quat::from_rotation_x(0.12);
        let mut guides =
            RopeGuides::with_extra_roots(&roots, base_count, 0.74, initial, HairMotion::Rod);
        let mut lines = BackHairLines::default();
        let mut curves = vec![Vec::new(); roots.len()];
        let crossings = |strokes: &[HairLine], chord_only: bool| {
            strokes
                .iter()
                .map(|line| {
                    let midpoint = line.midpoint.unwrap_or(line.end);
                    [(line.start, midpoint), (midpoint, line.end)]
                        .iter()
                        .filter(|&&(start, end)| {
                            start != end
                                && BODY_OBSTACLES.iter().any(|&shape| {
                                    (!chord_only
                                        || (!shape.contains(start) && !shape.contains(end)))
                                        && shape.intersects(start, end)
                                })
                        })
                        .count()
                })
                .sum::<usize>()
        };
        let mut before = [0; 2];
        let mut after = [0; 2];
        for frame in 0..225 {
            let roll = 1.30 * (frame as f32) * FRAME_SECONDS;
            let rotation = Quat::from_rotation_z(-roll) * initial;
            guides.advance(rotation, RodTuning::default());
            if frame % 5 == 4 {
                guides.for_each_preview_curve(|index, points| {
                    curves[index].clear();
                    curves[index].extend_from_slice(points);
                });
                lines.rebuild_from(
                    roots.len(),
                    |index| &curves[index],
                    |index| guides.rest_shape(index),
                    |_, p| p.position,
                    0.0,
                    1.0,
                    1,
                    None,
                    |_| false,
                );
                before[0] += crossings(&lines.strokes, false);
                before[1] += crossings(&lines.strokes, true);
                lines.rebuild_preview(
                    roots.len(),
                    |index| &curves[index],
                    |index| guides.rest_shape(index),
                    0.0,
                    SunAngle::Preset(0),
                    1.0,
                    None,
                );
                after[0] += crossings(&lines.strokes, false);
                after[1] += crossings(&lines.strokes, true);
            }
        }
        assert_eq!(
            after[0], after[1],
            "remaining contact is between clear samples"
        );
        assert!(
            after[0] * 2 < before[0],
            "body crossings should drop by at least half"
        );
    }
}


pub fn capture_stable_strands(
    curves: &[HairCurve],
    phase: f32,
    sway: f32,
    mut emit: impl FnMut(bool, Vec<Vec3>, Vec<f32>),
) {
    let roots = curves.iter().map(|curve| curve.points[0]).collect::<Vec<_>>();
    let neighbors = GuideNeighbors::new(&roots);
    let mut strand = [StrandPoint::default(); MAX_SEGMENTS + 2];
    for (index, curve) in curves.iter().enumerate() {
        let points = &curve.points[..usize::from(curve.point_count)];
        let segments = points.len() - 2;
        let rest_scale = rod_rest_units(segments, segments).recip();
        let split_start = rod_rest_units(segments - 2, segments) * rest_scale;
        let taper_scale = (ROOT_TAPER_LINKS * rest_scale)
            .min(ROOT_TAPER_MAX_PROGRESS)
            .min(split_start - TAPER_START)
            .recip();
        let mut draw = |points: &mut [StrandPoint], root| {
            smooth_root_knots(points, root);
            let vertices = points.iter().map(|point| curve.pose.point_to_world(point.position)).collect();
            let widths = points.iter().enumerate().map(|(index, point)| {
                let width = ROOT_LINE_WIDTH_PX - (ROOT_LINE_WIDTH_PX - 1.0) * (point.progress - TAPER_START) * taper_scale;
                let width = width.clamp(1.0, ROOT_LINE_WIDTH_PX);
                (width * tip_opacity(points.len() - 1 - index)).max(1.0)
            }).collect();
            emit(is_accent_guide(index), vertices, widths);
        };
        for (knot, (&position, vertex)) in points.iter().zip(&mut strand).enumerate() {
            *vertex = StrandPoint {
                position,
                progress: rod_rest_units(knot.saturating_sub(1), segments) * rest_scale,
            };
        }
        draw(&mut strand[..points.len()], RootRounding::Launch { fade_links: TIP_ALPHA_LINKS });
        for (rank, neighbor) in neighbors.for_guide(index).into_iter().enumerate() {
            let neighbor = &curves[neighbor.unwrap()];
            let mut count = 0;
            for_each_follower_line(index, rank, points, &neighbor.points[..usize::from(neighbor.point_count)], phase, sway, |start, end, from, to| {
                if count == 0 {
                    strand[0] = StrandPoint { position: start, progress: from };
                    count = 1;
                }
                strand[count] = StrandPoint { position: end, progress: to };
                count += 1;
            });
            draw(&mut strand[..count], RootRounding::Follower);
        }
    }
}
