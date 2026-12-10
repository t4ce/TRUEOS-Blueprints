//! The RDP color combiner, `(A - B) * C + D` per channel, for the inputs a
//! Fast3D display list can see: texel, shade, primitive and environment color.
//! One cycle uses the first formula; two cycles chain them through COMBINED.
//! Alpha is not combined: the few alpha selections that C offers read the
//! constants' alpha, a texel alpha of 1 and a shade alpha of 1.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Combiner {
    pub words: [u32; 2],
    pub primitive: [u8; 4],
    pub environment: [u8; 4],
    pub two_cycle: bool,
}

/// What a combiner does to a texture, as far as drawing it flat or from an
/// atlas is concerned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The texture does not matter.
    NoTexture,
    /// The texel alone (any tint is a constant that is not the shade).
    Decal,
    /// Texel times the shade, or times a constant.
    Modulate,
    /// Anything else, such as shade plus texel or a lerp between them.
    Other,
}

struct Inputs {
    texel: [f32; 3],
    texel_alpha: f32,
    shade: [f32; 3],
    primitive: [f32; 4],
    environment: [f32; 4],
    combined: [f32; 3],
}

fn unit(color: [u8; 4]) -> [f32; 4] {
    color.map(|value| f32::from(value) / 255.0)
}

impl Inputs {
    fn a(&self, select: u32) -> [f32; 3] {
        match select {
            0 => self.combined,
            1 | 2 => self.texel,
            3 => [self.primitive[0], self.primitive[1], self.primitive[2]],
            4 => self.shade,
            5 => [
                self.environment[0],
                self.environment[1],
                self.environment[2],
            ],
            6 => [1.0; 3],
            7 => [0.5; 3],
            _ => [0.0; 3],
        }
    }

    fn b(&self, select: u32) -> [f32; 3] {
        match select {
            0..=5 => self.a(select),
            _ => [0.0; 3],
        }
    }

    fn c(&self, select: u32) -> [f32; 3] {
        match select {
            0..=5 => self.a(select),
            7 => [self.combined[0]; 3],
            8 | 9 => [self.texel_alpha; 3],
            10 => [self.primitive[3]; 3],
            11 => [1.0; 3],
            12 => [self.environment[3]; 3],
            _ => [0.0; 3],
        }
    }

    fn d(&self, select: u32) -> [f32; 3] {
        match select {
            0..=5 => self.a(select),
            6 => [1.0; 3],
            _ => [0.0; 3],
        }
    }
}

impl Combiner {
    /// Combined color for a texel and a shade, both in 0..1.
    pub fn eval(&self, texel: [f32; 3], shade: [f32; 3]) -> [f32; 3] {
        self.eval_with_alpha(texel, 1.0, shade)
    }

    /// Whether the color depends on the texel's alpha (a blend of texel and
    /// shade by the texture's own alpha, as the Mario cap emblem does).
    pub fn uses_texel_alpha(&self) -> bool {
        let [w0, _] = self.words;
        let first = matches!((w0 >> 15) & 0x1f, 8 | 9);
        let second = self.two_cycle && matches!(w0 & 0x1f, 8 | 9);
        first || second
    }

    /// Like `eval`, with the texel's alpha (0..1) for the selections that read it.
    pub fn eval_with_alpha(&self, texel: [f32; 3], texel_alpha: f32, shade: [f32; 3]) -> [f32; 3] {
        let [w0, w1] = self.words;
        let mut inputs = Inputs {
            texel,
            texel_alpha,
            shade,
            primitive: unit(self.primitive),
            environment: unit(self.environment),
            combined: [0.0; 3],
        };
        let run = |inputs: &Inputs, a: u32, b: u32, c: u32, d: u32| -> [f32; 3] {
            let (a, b, c, d) = (inputs.a(a), inputs.b(b), inputs.c(c), inputs.d(d));
            std::array::from_fn(|i| ((a[i] - b[i]) * c[i] + d[i]).clamp(0.0, 1.0))
        };
        let first = run(
            &inputs,
            (w0 >> 20) & 0xf,
            (w1 >> 28) & 0xf,
            (w0 >> 15) & 0x1f,
            (w1 >> 15) & 0x7,
        );
        if !self.two_cycle {
            return first;
        }
        inputs.combined = first;
        run(
            &inputs,
            (w0 >> 5) & 0xf,
            (w1 >> 24) & 0xf,
            w0 & 0x1f,
            (w1 >> 6) & 0x7,
        )
    }

    /// Combined alpha for a texel alpha and a shade alpha (first cycle only;
    /// the selections that need a second texel or the LOD fraction read zero).
    pub fn alpha(&self, texel: f32, shade: f32) -> f32 {
        let [w0, w1] = self.words;
        let (primitive, environment) = (
            f32::from(self.primitive[3]) / 255.0,
            f32::from(self.environment[3]) / 255.0,
        );
        // Select codes shared by A, B and D: combined (zero in the first
        // cycle), texel, texel, primitive, shade, environment.
        let input = |select: u32| match select {
            1 | 2 => texel,
            3 => primitive,
            4 => shade,
            5 => environment,
            _ => 0.0,
        };
        let a = match (w0 >> 12) & 7 {
            6 => 1.0,
            select => input(select),
        };
        let b = input((w1 >> 12) & 7);
        let c = match (w0 >> 9) & 7 {
            1 => texel,
            3 => primitive,
            4 => shade,
            5 => environment,
            _ => 0.0,
        };
        let d = match (w1 >> 9) & 7 {
            6 => 1.0,
            select => input(select),
        };
        ((a - b) * c + d).clamp(0.0, 1.0)
    }

    /// `(0 - 0) * 0 + SHADE`.
    pub fn shade() -> Self {
        Self {
            words: [(15 << 20) | (31 << 15), (15 << 28) | (4 << 15)],
            primitive: [255; 4],
            environment: [255; 4],
            two_cycle: false,
        }
    }

    /// `(0 - 0) * 0 + TEXEL0`: what the RDP's copy cycle does.
    pub fn decal() -> Self {
        Self {
            words: [(15 << 20) | (31 << 15), (15 << 28) | (1 << 15)],
            primitive: [255; 4],
            environment: [255; 4],
            two_cycle: false,
        }
    }

    pub fn kind(&self) -> Kind {
        // 0.4 keeps sums of two inputs below the clamp.
        const LEVEL: f32 = 0.4;
        let probe = |texel: f32, shade: f32| self.eval([texel; 3], [shade; 3])[0];
        let (both, texel_only, shade_only, neither) = (
            probe(LEVEL, LEVEL),
            probe(LEVEL, 0.0),
            probe(0.0, LEVEL),
            probe(0.0, 0.0),
        );
        let near = |a: f32, b: f32| (a - b).abs() < 0.02;
        if near(both, shade_only) && near(texel_only, neither) {
            return Kind::NoTexture;
        }
        // Independent of the shade: the texel alone, or tinted by a constant.
        if near(both, texel_only) && near(shade_only, neither) {
            return Kind::Decal;
        }
        // Zero unless both texel and shade are present.
        if near(texel_only, 0.0) && near(shade_only, 0.0) && near(neither, 0.0) {
            return Kind::Modulate;
        }
        Kind::Other
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn combiner(a: u32, b: u32, c: u32, d: u32) -> Combiner {
        Combiner {
            words: [(a << 20) | (c << 15), (b << 28) | (d << 15)],
            primitive: [255, 128, 0, 255],
            environment: [0, 0, 0, 255],
            two_cycle: false,
        }
    }

    #[test]
    fn the_common_forms_are_told_apart() {
        // MODULATE: (TEXEL0 - 0) * SHADE + 0
        let modulate = combiner(1, 15, 4, 7);
        assert_eq!(modulate.kind(), Kind::Modulate);
        assert_eq!(modulate.eval([0.5; 3], [0.5; 3]), [0.25; 3]);
        // DECAL: (0 - 0) * 0 + TEXEL0
        assert_eq!(combiner(15, 15, 31, 1).kind(), Kind::Decal);
        assert_eq!(Combiner::decal().kind(), Kind::Decal);
        // BLENDRGBA: (TEXEL0 - SHADE) * TEXEL0 alpha + SHADE, the cap emblem.
        let blend = combiner(1, 4, 8, 4);
        assert!(blend.uses_texel_alpha() && !Combiner::decal().uses_texel_alpha());
        assert_eq!(blend.eval_with_alpha([1.0; 3], 0.0, [0.4; 3]), [0.4; 3]);
        assert_eq!(blend.eval_with_alpha([1.0; 3], 1.0, [0.4; 3]), [1.0; 3]);
        // The dialog box: SHADE * ENVIRONMENT color, alpha SHADE * ENVIRONMENT.
        let dialog = Combiner {
            words: [0xfc42ca85, 0xff97ffff],
            primitive: [128, 128, 128, 255],
            environment: [0, 0, 0, 150],
            two_cycle: false,
        };
        assert_eq!(dialog.eval([0.0; 3], [1.0; 3]), [0.0; 3]);
        assert!((dialog.alpha(1.0, 1.0) - 150.0 / 255.0).abs() < 1.0e-3);
        assert_eq!(
            Combiner::decal().eval([0.2, 0.4, 0.6], [1.0; 3]),
            [0.2, 0.4, 0.6]
        );
        // SHADE only: (0 - 0) * 0 + SHADE
        assert_eq!(combiner(15, 15, 31, 4).kind(), Kind::NoTexture);
        // Shine added to the shade: (TEXEL0 - 0) * ENV + SHADE with white ENV.
        let shine = Combiner {
            environment: [255; 4],
            ..combiner(1, 15, 5, 4)
        };
        assert_eq!(shine.kind(), Kind::Other);
        // A black shine texel leaves the shade alone: the face keeps its color.
        assert!((shine.eval([0.0; 3], [0.3; 3])[0] - 0.3).abs() < 1e-6);
    }

    #[test]
    fn primitive_color_tints_a_texel_without_using_the_shade() {
        // (TEXEL0 - 0) * PRIM + 0
        let tinted = combiner(1, 15, 3, 7);
        assert_eq!(tinted.kind(), Kind::Decal);
        assert_eq!(tinted.eval([1.0; 3], [0.0; 3]), [1.0, 128.0 / 255.0, 0.0]);
    }

    #[test]
    fn two_cycles_chain_through_combined() {
        // Cycle 1 modulates, cycle 2 adds nothing: (COMBINED - 0) * 1... use
        // COMBINED as A with C = ONE-like via D: (COMBINED - 0) * 0 + COMBINED.
        let mut chained = combiner(1, 15, 4, 7);
        chained.two_cycle = true;
        chained.words[0] |= 0 << 5;
        chained.words[0] |= 31;
        chained.words[1] |= (15 << 24) | (0 << 6);
        assert_eq!(chained.eval([0.5; 3], [0.5; 3]), [0.25; 3]);
    }
}
