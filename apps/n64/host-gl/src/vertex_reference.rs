fn signed_bits(value: u32, bits: u32) -> i32 {
    let mask = (1 << bits) - 1;
    let sign = 1 << (bits - 1);
    ((value & mask) ^ sign) as i32 - sign as i32
}

/// Expected vertex-shader outputs, for host conformance checks only.
pub fn vertices(words: &[u32; 8], instance: u32, depth: bool, color: bool) -> [[f32; 8]; 12] {
    let yh = signed_bits(words[1], 14);
    let ym = signed_bits(words[1] >> 16, 14);
    let yl = signed_bits(words[0], 14);
    let x = |word| signed_bits(word, 28) as f32 / 65536.0;
    let slope = |word| signed_bits(word >> 2, 28) as f32 / 65536.0;
    let top = (yh & !3) as f32;
    let y = |value| value as f32 * 0.25;
    let major = |value| x(words[4]) + slope(words[5]) * (value as f32 - top);
    let upper = |value| x(words[6]) + slope(words[7]) * (value as f32 - top);
    let h0 = [major(yh), y(yh)];
    let m0 = [upper(yh), y(yh)];
    let h1 = [major(ym), y(ym)];
    let m1 = [upper(ym), y(ym)];
    let l0 = [x(words[2]), y(ym)];
    let h2 = [major(yl), y(yl)];
    let l2 = [x(words[2]) + slope(words[3]) * (yl - ym) as f32, y(yl)];
    let positions = [h0, m0, h1, h1, m0, m1, h1, l0, h2, h2, l0, l2];
    let z = if depth {
        -0.8 + (instance.wrapping_mul(17) % 1024) as f32 * (1.6 / 1023.0)
    } else {
        0.0
    };
    let shade = 0.30 + (instance.wrapping_mul(7) % 13) as f32 * 0.045;
    let tint = if color {
        [
            0.35 + (instance.wrapping_mul(3) % 7) as f32 * 0.10,
            0.35 + (instance.wrapping_mul(5).wrapping_add(2) % 7) as f32 * 0.10,
            0.35 + (instance.wrapping_mul(2).wrapping_add(4) % 7) as f32 * 0.10,
        ]
    } else {
        [1.0; 3]
    };
    positions.map(|p| {
        [
            p[0] / 640.0 * 2.0 - 1.0,
            1.0 - p[1] / 480.0 * 2.0,
            z,
            1.0,
            shade,
            tint[0],
            tint[1],
            tint[2],
        ]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_edge_positions_and_instance_outputs() {
        let words = [
            200,
            120 << 16 | 40,
            30 << 16,
            1 << 16,
            10 << 16,
            0,
            10 << 16,
            1 << 16,
        ];
        let output = vertices(&words, 1, true, true);
        assert_eq!(output[0][0], 10.0 / 640.0 * 2.0 - 1.0);
        assert_eq!(output[0][1], 1.0 - 10.0 / 480.0 * 2.0);
        assert_eq!(output[5][0], 30.0 / 640.0 * 2.0 - 1.0);
        assert_eq!(output[11][0], 50.0 / 640.0 * 2.0 - 1.0);
        assert_eq!(output[0][2], -0.8 + 17.0 * (1.6 / 1023.0));
        assert_eq!(output[0][4], 0.30 + 7.0 * 0.045);
        let negative = [0x3ffc, 0x3ffc | (0x3ffc << 16), 0, 0, 0x0fff_0000, 0, 0, 0];
        let output = vertices(&negative, 0, false, false);
        assert_eq!(output[0][0], -1.0 / 640.0 * 2.0 - 1.0);
        assert_eq!(output[0][1], 1.0 + 1.0 / 480.0 * 2.0);
        assert_eq!(&output[0][5..], &[1.0, 1.0, 1.0]);
    }
}
