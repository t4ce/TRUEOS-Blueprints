use anyhow::{Context, Result, ensure};
use glam::{Mat4, Vec3};

// The dangling star attaches partway up the right outer ribbon (group 11).
const PENDANT_RIBBON: usize = 10;
const PENDANT_ATTACHMENT_Y: f32 = 1.5049;
const ROOT_CAP: f32 = 0.012;
const HEAD_LAG: f32 = 0.028;
const WIND_GAIN: f32 = 0.00035;
const RESPONSE_SECONDS: f32 = 0.075;
const FLEX_AMPLITUDE: f32 = 3.0;
const FRONT_HAIR_HORIZONTAL_GAIN: f32 = 1.33;
const SEAM_FEATHER: f32 = 0.008;
const PINNED_TIP_FEATHER: f32 = 0.04;

struct Leaf {
    tip: Vec3,
    sideways: Vec3,
    horizontal_gain: f32,
    root_y: f32,
    direction: f32,
    free_height: f32,
    bend: Vec3,
}

/// Head-local flex for the short hair curls and hairband ribbons.
#[derive(Default)]
pub struct ShortHairFlex {
    leaves: Vec<Leaf>,
    previous_head: Option<Mat4>,
}

impl ShortHairFlex {
    /// Register bind positions in group order, with ribbon tips rising from their roots.
    pub fn add_leaf(
        &mut self,
        positions: impl Iterator<Item = Vec3> + Clone,
        rises: bool,
    ) -> Result<()> {
        self.leaves.push(Leaf::new(positions, rises, None, 1.0)?);
        Ok(())
    }

    /// Register a falling leaf that takes its motion from one authored tip.
    pub fn add_downward_leaf(
        &mut self,
        positions: impl Iterator<Item = Vec3> + Clone,
        tip: Vec3,
        horizontal_gain: f32,
    ) -> Result<()> {
        self.leaves
            .push(Leaf::new(positions, false, Some(tip), horizontal_gain)?);
        Ok(())
    }

    /// Register an authored front curl and return its per-vertex flex weights.
    pub fn add_front_lock(
        &mut self,
        positions: impl Iterator<Item = Vec3> + Clone,
        is_static: impl Fn(Vec3) -> bool,
    ) -> Result<Vec<f32>> {
        let tip = positions
            .clone()
            .min_by(|a, b| a.y.total_cmp(&b.y))
            .context("authored short-curl group is empty")?;
        self.add_downward_leaf(positions.clone(), tip, FRONT_HAIR_HORIZONTAL_GAIN)?;
        let seam: Vec<_> = positions
            .clone()
            .filter(|&position| is_static(position))
            .collect();
        let tip_seam = seam
            .iter()
            .map(|point| point.y)
            .filter(|&y| y - tip.y <= SEAM_FEATHER)
            .max_by(f32::total_cmp);
        Ok(positions
            .map(|point| {
                let pinned_tip = tip_seam.map_or(1.0, |y| feather(point.y - y, PINNED_TIP_FEATHER));
                let distance = seam
                    .iter()
                    .map(|&anchor| point.distance_squared(anchor))
                    .fold(f32::INFINITY, f32::min)
                    .sqrt();
                pinned_tip * feather(distance, SEAM_FEATHER)
            })
            .collect())
    }

    /// Clear bend and pose history when playback starts or seeks.
    pub fn reset(&mut self, head: Mat4) {
        self.previous_head = Some(head);
        for leaf in &mut self.leaves {
            leaf.bend = Vec3::ZERO;
        }
    }

    /// Update the bend from displayed head motion and world-space wind acceleration.
    pub fn advance(&mut self, head: Mat4, dt: f32, wind_at: impl Fn(Vec3) -> Vec3) {
        if !dt.is_finite() || dt <= 0.0 {
            return;
        }
        let previous = self.previous_head.replace(head).unwrap_or(head);
        let world_to_head = head.inverse();
        let previous_in_head = world_to_head * previous;
        let blend = 1.0 - (-dt / RESPONSE_SECONDS).exp();
        for leaf in &mut self.leaves {
            let drag = (previous_in_head.transform_point3(leaf.tip) - leaf.tip) * (HEAD_LAG / dt);
            let wind = wind_at(head.transform_point3(leaf.tip));
            let drive = drag + WIND_GAIN * world_to_head.transform_vector3(wind);
            let lift_limit = 0.075 * leaf.free_height;
            let side_limit = 0.035 * leaf.free_height;
            let lift = drive.y.clamp(-lift_limit, lift_limit);
            let sideways = drive.dot(leaf.sideways).clamp(-side_limit, side_limit);
            let target = Vec3::Y * lift + leaf.sideways * sideways;
            leaf.bend = leaf.bend.lerp(target, blend);
        }
    }

    /// Return displacement and a corrected normal in head space for a zero-based group.
    pub fn deform(&self, group: usize, bind_y: f32, local_normal: Vec3) -> (Vec3, Vec3) {
        let leaf = &self.leaves[group];
        let bend = FLEX_AMPLITUDE * leaf.bend * Vec3::new(leaf.horizontal_gain, 1.0, 1.0);
        let t = leaf.progress(bind_y);
        let slope = leaf.direction * 2.0 * t / leaf.free_height;
        let normal =
            local_normal - Vec3::Y * (slope * local_normal.dot(bend) / (1.0 + slope * bend.y));
        (bend * t * t, normal)
    }

    /// Translate the star with its ribbon attachment in head space.
    pub fn pendant_offset(&self) -> Vec3 {
        let ribbon = &self.leaves[PENDANT_RIBBON];
        ribbon.bend * (FLEX_AMPLITUDE * ribbon.progress(PENDANT_ATTACHMENT_Y).powi(2))
    }
}

fn feather(distance: f32, span: f32) -> f32 {
    let t = (distance / span).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

impl Leaf {
    fn new(
        positions: impl Iterator<Item = Vec3> + Clone,
        rises: bool,
        tip: Option<Vec3>,
        horizontal_gain: f32,
    ) -> Result<Self> {
        let low = positions.clone().map(|p| p.y).fold(f32::INFINITY, f32::min);
        let high = positions
            .clone()
            .map(|p| p.y)
            .fold(f32::NEG_INFINITY, f32::max);
        let free_height = high - low - ROOT_CAP;
        ensure!(
            free_height.is_finite() && free_height > 0.0,
            "curl has no free span"
        );
        let center = |end: f32| {
            let points = positions.clone().filter(|p| (p.y - end).abs() <= ROOT_CAP);
            points.clone().sum::<Vec3>() / points.count() as f32
        };
        let (root_y, tip_y, direction) = if rises {
            (low, high, 1.0)
        } else {
            (high, low, -1.0)
        };
        let root = center(root_y);
        let tip = tip.unwrap_or_else(|| center(tip_y));
        let sideways = (tip - root).cross(Vec3::Y).normalize_or(Vec3::X);
        Ok(Self {
            tip,
            sideways,
            horizontal_gain,
            root_y: root_y + direction * ROOT_CAP,
            direction,
            free_height,
            bend: Vec3::ZERO,
        })
    }

    fn progress(&self, y: f32) -> f32 {
        (self.direction * (y - self.root_y) / self.free_height).clamp(0.0, 1.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn horizontal_gain_changes_only_front_view_side_travel() {
        let positions = [Vec3::new(0.05, 1.48, 0.0), Vec3::new(0.05, 1.27, 0.0)];
        let tip = positions[1];
        let mut flex = ShortHairFlex::default();
        flex.add_downward_leaf(positions.into_iter(), tip, 1.0)
            .unwrap();
        flex.add_downward_leaf(positions.into_iter(), tip, 1.33)
            .unwrap();
        flex.advance(Mat4::IDENTITY, 1.0 / 45.0, |_| Vec3::new(10.0, 10.0, 0.0));

        let (original, _) = flex.deform(0, tip.y, Vec3::Z);
        let (wider, _) = flex.deform(1, tip.y, Vec3::Z);
        assert!(original.x > 0.0 && original.y > 0.0);
        assert!(wider.abs_diff_eq(original * Vec3::new(1.33, 1.0, 1.0), 1e-6));
    }
}
