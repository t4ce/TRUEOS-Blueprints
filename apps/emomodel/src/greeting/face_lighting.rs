pub(super) fn sheen(half_alignment: f32, diffuse: f32) -> f32 {
    let h = half_alignment.clamp(0.0, 1.0);
    let h2 = h * h;
    let h4 = h2 * h2;
    let h8 = h4 * h4;
    0.038 * h8 * h8 * diffuse
}
