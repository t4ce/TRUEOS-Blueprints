use glam::Vec3;

use crate::{
    HairCurve, ROOT_SRGB,
    guide_followers::{FOLLOWERS_PER_GUIDE, for_each_follower_line},
    guide_neighbors::{GuideNeighbors, is_accent_guide},
    hair_rope::{MAX_SEGMENTS, rod_rest_units},
    obstacle::{BODY_OBSTACLES, HAIR_CLEARANCE, HEAD, preview_hair_contact},
    tip_rounding::{RootRounding, StrandPoint, for_each_rounded_span, shoulder_fillet},
};

pub const ROOT_LINE_WIDTH_PX: f32 = 3.0;
pub const FOLLOWER_DRIFT_HZ: f32 = 0.55;
pub const MAX_LINE_PIECES_PER_GUIDE: usize = (MAX_SEGMENTS + 1 + 6) * (1 + FOLLOWERS_PER_GUIDE);
// Representative lit midtone sampled from the authored side locks.
pub const ACCENT_HAIR_SRGB: [u8; 3] = [92, 78, 111];

const TAPER_START: f32 = 0.5;
const ROOT_TAPER_LINKS: f32 = 4.0;
const ROOT_TAPER_MAX_PROGRESS: f32 = 0.55;
const TIP_ALPHA_LINKS: usize = 5;
const PENULTIMATE_TIP_ALPHA: f32 = 0.66;
const FINAL_TIP_ALPHA: f32 = 0.50;
const BEND_HIGHLIGHT_FRACTION: f32 = 0.08;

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
    /// Signed ramp values at the start, midpoint, and end. Clamp at the pixel
    /// so the highlight can start or end partway through a long span.
    pub bend_light: [f32; 3],
}

impl HairLine {
    fn chord_lengths(&self) -> [f32; 2] {
        self.midpoint.map_or_else(
            || [0.5 * self.start.distance(self.end); 2],
            |middle| [self.start.distance(middle), middle.distance(self.end)],
        )
    }
}

#[derive(Default)]
pub struct BackHairLines {
    pub strokes: Vec<HairLine>,
    roots: Vec<Vec3>,
    neighbors: Option<GuideNeighbors>,
}

impl BackHairLines {
    /// Build the display strokes in world space from a complete guide pose.
    /// A retained animation may sample one family per stride to fit its mesh budget.
    pub fn rebuild(&mut self, curves: &[HairCurve], phase: f32, stride: usize) {
        self.rebuild_from(
            curves.len(),
            |index| {
                let curve = &curves[index];
                &curve.points[..usize::from(curve.point_count)]
            },
            |index, point| curves[index].pose.point_to_world(point.position),
            phase,
            stride,
            false,
        );
    }

    /// Build the same line geometry in preview coordinates and report the guide
    /// and follower segment counts.
    pub fn rebuild_preview<'a>(
        &mut self,
        guide_count: usize,
        points_at: impl Fn(usize) -> &'a [Vec3],
        phase: f32,
    ) -> [usize; 2] {
        self.rebuild_from(
            guide_count,
            points_at,
            |_, point| {
                if point.progress == 0.0 {
                    // The authored root and launch join intentionally thread
                    // through the head. All moving samples stay outside.
                    point.position
                } else {
                    preview_hair_contact(point.position)
                }
            },
            phase,
            1,
            true,
        )
    }

    fn rebuild_from<'a>(
        &mut self,
        guide_count: usize,
        points_at: impl Fn(usize) -> &'a [Vec3],
        project: impl Fn(usize, StrandPoint) -> Vec3,
        phase: f32,
        stride: usize,
        round_shoulders: bool,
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
            self.neighbors = Some(GuideNeighbors::new(&self.roots));
        }
        let neighbors = self.neighbors.as_ref().unwrap();
        let stride = stride.max(1);
        let mut counts = [0, 0];
        let mut strand = [StrandPoint::default(); MAX_SEGMENTS + 2];
        for (chunk, first) in (0..guide_count).step_by(stride).enumerate() {
            let index = first + chunk % stride.min(guide_count - first);
            let points = points_at(index);
            let color = if is_accent_guide(index) {
                ACCENT_HAIR_SRGB
            } else {
                ROOT_SRGB
            };
            let rod_segments = points.len() - 2;
            let rest_scale = rod_rest_units(rod_segments, rod_segments).recip();
            let split_start = rod_rest_units(rod_segments - 2, rod_segments) * rest_scale;
            let taper_scale = (ROOT_TAPER_LINKS * rest_scale)
                .min(ROOT_TAPER_MAX_PROGRESS)
                .min(split_start - TAPER_START)
                .recip();
            let width = |progress: f32| {
                ROOT_LINE_WIDTH_PX
                    - (ROOT_LINE_WIDTH_PX - 1.0) * (progress - TAPER_START) * taper_scale
            };
            let mut draw_strand = |points: &[StrandPoint], root| {
                let first = self.strokes.len();
                let pieces = for_each_rounded_span(points, root, |from, to, mid, tip_link| {
                    self.strokes.push(HairLine {
                        start: project(index, from),
                        end: project(index, to),
                        midpoint: mid.map(|point| project(index, point)),
                        start_width_px: width(from.progress),
                        end_width_px: width(to.progress),
                        midpoint_width_px: width(
                            mid.map_or((from.progress + to.progress) * 0.5, |p| p.progress),
                        ),
                        color,
                        opacity: tip_opacity(tip_link),
                        bend_light: [0.0; 3],
                    });
                });
                pieces
                    + if round_shoulders {
                        round_shoulder_contact(&mut self.strokes, first)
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
                &strand[..points.len()],
                RootRounding::Launch {
                    fade_links: TIP_ALPHA_LINKS,
                },
            );
            for (rank, neighbor) in neighbors.for_guide(index).into_iter().enumerate() {
                if let Some(neighbor) = neighbor {
                    let mut count = 0;
                    for_each_follower_line(
                        index,
                        rank,
                        points,
                        points_at(neighbor),
                        phase,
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
                    counts[1] += draw_strand(&strand[..count], RootRounding::Follower);
                }
            }
        }
        counts
    }
}

fn round_shoulder_contact(strokes: &mut Vec<HairLine>, first: usize) -> usize {
    const EDGE_MARGIN: f32 = HAIR_CLEARANCE + 0.012;
    let mut selected = None;
    let mut strongest = 0.0005_f32.powi(2);
    let mut consider = |index, inside_span, before, joint: Vec3, after| {
        if !(1.12..=1.29).contains(&joint.y) {
            return;
        }
        let near_shoulder = [2, 3, 5, 8].into_iter().any(|index| {
            let shape = BODY_OBSTACLES[index];
            ((joint - shape.center) / (shape.radii + EDGE_MARGIN)).length_squared() <= 1.0
        });
        if !near_shoulder {
            return;
        }
        let Some([entry, center, exit]) = shoulder_fillet(before, joint, after) else {
            return;
        };
        let bend = center.distance_squared(joint);
        if bend <= strongest {
            return;
        }
        // The solver leaves clearance around the proxies. Use some of that
        // room only when both new chords clear the body and head.
        if BODY_OBSTACLES
            .iter()
            .chain([&HEAD])
            .any(|shape| shape.intersects(entry, center) || shape.intersects(center, exit))
        {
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
        (
            HairLine {
                end: midpoint,
                end_width_px: line.midpoint_width_px,
                midpoint: None,
                ..line
            },
            HairLine {
                start: midpoint,
                start_width_px: line.midpoint_width_px,
                midpoint: None,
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
    let entry_width = incoming.end_width_px
        + (incoming_width - incoming.end_width_px)
            * (entry.distance(joint) / before.distance(joint));
    let exit_width = outgoing.start_width_px
        + (outgoing_width - outgoing.start_width_px)
            * (exit.distance(joint) / after.distance(joint));
    let replaced = if inside_span { 1 } else { 2 };
    strokes.splice(
        index..index + replaced,
        [
            HairLine {
                end: entry,
                end_width_px: entry_width,
                ..incoming
            },
            HairLine {
                start: entry,
                end: center,
                midpoint: None,
                start_width_px: entry_width,
                ..incoming
            },
            HairLine {
                start: center,
                end: exit,
                midpoint: None,
                end_width_px: exit_width,
                ..outgoing
            },
            HairLine {
                start: exit,
                start_width_px: exit_width,
                ..outgoing
            },
        ],
    );
    paint_bend_highlight(&mut strokes[first..], index + 2 - first);
    2
}

fn paint_bend_highlight(strokes: &mut [HairLine], center: usize) {
    let length: f32 = strokes.iter().flat_map(HairLine::chord_lengths).sum();
    let radius = 0.5 * BEND_HIGHLIGHT_FRACTION * length;
    let (before, after) = strokes.split_at_mut(center);
    write_highlight_weights(before.iter_mut().rev(), radius, true);
    write_highlight_weights(after.iter_mut(), radius, false);
}

fn write_highlight_weights<'a>(
    strokes: impl Iterator<Item = &'a mut HairLine>,
    radius: f32,
    reverse: bool,
) {
    let mut distance = 0.0;
    for stroke in strokes {
        if distance >= radius {
            break;
        }
        let mut lengths = stroke.chord_lengths();
        if reverse {
            lengths.reverse();
        }
        let start = 1.0 - distance / radius;
        distance += lengths[0];
        let middle = 1.0 - distance / radius;
        distance += lengths[1];
        let end = 1.0 - distance / radius;
        stroke.bend_light = if reverse {
            [end, middle, start]
        } else {
            [start, middle, end]
        };
    }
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
            bend_light: [0.0; 3],
        };
        let corner_dot = (joint - before)
            .normalize()
            .dot((after - joint).normalize());
        let mut strokes = vec![line(before, joint, 1.0), line(joint, after, 0.915)];
        assert_eq!(round_shoulder_contact(&mut strokes, 0), 2);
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
        assert_eq!(round_shoulder_contact(&mut unsafe_cut, 0), 0);
        assert_eq!(unsafe_cut[0].end, near_surface);

        // An outer strand from the rear-view preview: contact pushed its
        // existing render midpoint sideways into the visible shoulder corner.
        let mut strokes = vec![HairLine {
            midpoint: Some(Vec3::new(-0.13679, 1.21425, 0.08467)),
            ..line(
                Vec3::new(-0.10512, 1.25345, 0.07317),
                Vec3::new(-0.12878, 1.17714, 0.07817),
                1.0,
            )
        }];
        assert_eq!(round_shoulder_contact(&mut strokes, 0), 2);
        assert_eq!(strokes.len(), 4);
        let strand_length: f32 = strokes.iter().flat_map(HairLine::chord_lengths).sum();
        assert_eq!(strokes[0].bend_light, [0.0; 3]);
        assert_eq!(strokes[1].bend_light[2], 1.0);
        assert_eq!(strokes[2].bend_light[0], 1.0);
        assert_eq!(strokes[3].bend_light, [0.0; 3]);
        let rise = strokes[1].start.distance(strokes[1].end) / (1.0 - strokes[1].bend_light[0]);
        let fall = strokes[2].start.distance(strokes[2].end) / (1.0 - strokes[2].bend_light[2]);
        assert!((rise + fall - BEND_HIGHLIGHT_FRACTION * strand_length).abs() < 1e-6);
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
        let counts = lines.rebuild_preview(curves.len(), |index| &curves[index], 0.0);

        assert!(counts[1] > 0);
        assert_eq!(lines.strokes[0].start, root);
        assert_eq!(lines.strokes[0].end, launch);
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
                    |_, p| p.position,
                    0.0,
                    1,
                    false,
                );
                before[0] += crossings(&lines.strokes, false);
                before[1] += crossings(&lines.strokes, true);
                lines.rebuild_preview(roots.len(), |index| &curves[index], 0.0);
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
