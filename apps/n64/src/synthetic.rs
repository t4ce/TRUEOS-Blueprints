use super::append_words;

#[derive(Clone, Copy)]
pub struct Features {
    pub scissor: bool,
    pub texture: bool,
    pub depth: bool,
}

#[derive(Clone, Copy)]
pub struct Stage {
    pub name: &'static str,
    pub triangles: usize,
    pub features: Features,
}

pub const STAGES: [Stage; 3] = [
    Stage {
        name: "min",
        triangles: 512,
        features: Features {
            scissor: false,
            texture: false,
            depth: false,
        },
    },
    Stage {
        name: "medium",
        triangles: 8192,
        features: Features {
            scissor: true,
            texture: true,
            depth: false,
        },
    },
    Stage {
        name: "stress",
        triangles: 65536,
        features: Features {
            scissor: true,
            texture: true,
            depth: true,
        },
    },
];

pub const TRACE_FEATURES: Features = Features {
    scissor: false,
    texture: false,
    depth: false,
};

fn hash(mut value: u32) -> u32 {
    value ^= value >> 16;
    value = value.wrapping_mul(0x7feb352d);
    value ^= value >> 15;
    value = value.wrapping_mul(0x846ca68b);
    value ^ (value >> 16)
}

fn fixed_x(x: i32) -> u32 {
    ((x << 16) as u32) & 0x0fff_ffff
}

fn fixed_slope(dx: i32, dy_quarters: i32) -> u32 {
    (((dx * 65536 / dy_quarters) as u32) & 0x0fff_ffff) << 2
}

/// Produce the same eight edge words consumed by the trace visualization.
pub fn generate(bytes: &mut Vec<u8>, count: usize, seconds: f32) {
    bytes.clear();
    bytes.reserve(count * 32);
    let (sin, cos) = (seconds * 0.35).sin_cos();
    for i in 0..count {
        let a = hash(i as u32 + 1);
        let b = hash(a);
        let x = (a % 560) as f32 - 280.0;
        let y = (b % 380) as f32 - 190.0;
        let px = (320.0 + x * cos - y * sin) as i32;
        let py = (240.0 + x * sin + y * cos) as i32;
        let size = 8 + ((a >> 20) % 12) as i32;
        let half = size / 2;
        let top = px;
        let middle = px - size / 2;
        let bottom = px + size / 2;
        let yh = py * 4;
        let ym = (py + half) * 4;
        let yl = (py + size) * 4;
        let packed_y = |value: i32| (value as u32) & 0x3fff;
        let words = [
            packed_y(yl),
            packed_y(yh) | (packed_y(ym) << 16),
            fixed_x(middle),
            fixed_slope(bottom - middle, yl - ym),
            fixed_x(top),
            fixed_slope(bottom - top, yl - yh),
            fixed_x(top),
            fixed_slope(middle - top, ym - yh),
        ];
        append_words(bytes, &words);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_requested_count_and_animated_edges() {
        let mut first = Vec::new();
        let mut second = Vec::new();
        generate(&mut first, 512, 0.0);
        generate(&mut second, 512, 1.0);
        assert_eq!(first.len(), 512 * 32);
        assert_ne!(first, second);
        generate(&mut second, 3, 0.0);
        assert_eq!(second.len(), 3 * 32);
        assert_eq!(&first[..3 * 32], &second);
    }
}
