pub const LINE_INDICES: [usize; 16] = [0, 2, 2, 5, 1, 3, 4, 6, 0, 1, 2, 3, 2, 4, 5, 6];

fn signed_bits(value: u32, bits: u32) -> i32 {
    let sign = 1u32 << (bits - 1);
    (((value & ((1 << bits) - 1)) ^ sign) as i32) - sign as i32
}

pub fn edge_points(words: &[u32; 8]) -> [[f32; 2]; 7] {
    let yh = signed_bits(words[1], 14);
    let ym = signed_bits(words[1] >> 16, 14);
    let yl = signed_bits(words[0], 14);
    let x = |value| signed_bits(value, 28) as f32 / 65536.0;
    let slope = |value| signed_bits(value >> 2, 28) as f32 / 65536.0;
    let top = (yh & !3) as f32;
    let major = |y| x(words[4]) + slope(words[5]) * (y as f32 - top);
    let upper = |y| x(words[6]) + slope(words[7]) * (y as f32 - top);
    let y = |value| value as f32 * 0.25;
    [
        [major(yh), y(yh)],
        [upper(yh), y(yh)],
        [major(ym), y(ym)],
        [upper(ym), y(ym)],
        [x(words[2]), y(ym)],
        [major(yl), y(yl)],
        [x(words[2]) + slope(words[3]) * (yl - ym) as f32, y(yl)],
    ]
}
