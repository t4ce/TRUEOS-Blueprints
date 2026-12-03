use glam::{Mat4, Vec3};

#[inline]
pub(super) fn is_perspective(matrix: Mat4) -> bool {
    matrix.row(3).truncate() != Vec3::ZERO
}

#[inline]
pub(super) fn project(matrix: Mat4, world: Vec3) -> Vec3 {
    if !is_perspective(matrix) {
        return matrix.transform_point3(world);
    }

    // Match the native skinning kernel's positive W and finite coordinate checks.
    let clip = matrix * world.extend(1.0);
    if clip.w.is_finite() && clip.w > 1e-8 {
        let ndc = clip.truncate() / clip.w;
        if ndc.is_finite() {
            return ndc.clamp(Vec3::splat(-4096.0), Vec3::splat(4096.0));
        }
    }
    Vec3::splat(2.0)
}

pub(super) fn units_per_ndc_y(matrix: Mat4, world: Vec3) -> f32 {
    let depth_row = matrix.row(3);
    let depth_axis = depth_row.truncate();
    let mut vertical = matrix.row(1).truncate();
    if depth_axis != Vec3::ZERO {
        // Off-center framing adds a depth component to the vertical projection row.
        vertical -= depth_axis * (vertical.dot(depth_axis) / depth_axis.length_squared());
    }
    depth_row.dot(world.extend(1.0)).max(1e-8) / vertical.length().max(1e-6)
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::camera::rh::proj::directx::perspective;

    #[test]
    fn perspective_divides_by_depth_and_guards_the_camera_plane() {
        let matrix = perspective(0.9, 1.6, 0.1, 50.0);
        let world = Vec3::new(0.2, 0.3, -2.0);
        assert!(project(matrix, world).abs_diff_eq(matrix.project_point3(world), 1e-6));
        assert_eq!(project(matrix, Vec3::ZERO), Vec3::splat(2.0));
        assert_eq!(project(matrix, Vec3::Z), Vec3::splat(2.0));
    }

    #[test]
    fn vertical_scale_matches_projected_delta_with_a_shifted_lens() {
        let mut matrix = perspective(0.9, 1.6, 0.1, 50.0);
        matrix.z_axis.y += 0.4;
        let world = Vec3::new(0.2, 0.3, -2.0);
        let projected_delta = project(matrix, world + Vec3::Y) - project(matrix, world);
        assert!((units_per_ndc_y(matrix, world) * projected_delta.y - 1.0).abs() < 1e-6);
    }
}
