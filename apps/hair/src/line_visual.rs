use glam::Vec3;

use crate::{
    HairCurve, ROOT_SRGB,
    guide_followers::{FOLLOWERS_PER_GUIDE, for_each_follower_line},
    guide_neighbors::{GuideNeighbors, is_accent_guide},
    hair_rope::{MAX_SEGMENTS, rod_rest_units},
    obstacle::preview_hair_contact,
    tip_rounding::{RootRounding, StrandPoint, for_each_rounded_span},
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
        )
    }

    fn rebuild_from<'a>(
        &mut self,
        guide_count: usize,
        points_at: impl Fn(usize) -> &'a [Vec3],
        project: impl Fn(usize, StrandPoint) -> Vec3,
        phase: f32,
        stride: usize,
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
            let mut span =
                |from: StrandPoint, to: StrandPoint, mid: Option<StrandPoint>, tip_link| {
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
                    });
                };

            for (knot, (&position, vertex)) in points.iter().zip(&mut strand).enumerate() {
                *vertex = StrandPoint {
                    position,
                    progress: rod_rest_units(knot.saturating_sub(1), rod_segments) * rest_scale,
                };
            }
            counts[0] += for_each_rounded_span(
                &strand[..points.len()],
                RootRounding::Launch {
                    fade_links: TIP_ALPHA_LINKS,
                },
                &mut span,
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
                    counts[1] +=
                        for_each_rounded_span(&strand[..count], RootRounding::Follower, &mut span);
                }
            }
        }
        counts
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
