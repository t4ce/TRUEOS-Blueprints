use super::{BottomStyle, OutfitAppearance, Surface, TopStyle, smooth};

const FADE_NS: u64 = 350_000_000;
const SHRINK_NS: u64 = 650_000_000;
const FINISH_NS: u64 = 1_750_000_000;

pub(crate) struct OutfitMotion {
    from: OutfitAppearance,
    target: OutfitAppearance,
    started_ns: u64,
    duration_ns: u64,
}

impl OutfitMotion {
    pub(crate) fn new(from: OutfitAppearance, target: TopStyle, now_ns: u64) -> Self {
        Self::with_duration(from, target, now_ns, FINISH_NS)
    }

    pub(crate) fn with_duration(
        from: OutfitAppearance,
        target: TopStyle,
        now_ns: u64,
        duration_ns: u64,
    ) -> Self {
        Self {
            from,
            target: OutfitAppearance::from_style(target),
            started_ns: now_ns,
            duration_ns,
        }
    }

    pub(crate) fn is_active(&self, now_ns: u64) -> bool {
        now_ns.saturating_sub(self.started_ns) < self.duration_ns
    }

    pub(crate) fn sample(&self, now_ns: u64) -> OutfitAppearance {
        let elapsed = now_ns.saturating_sub(self.started_ns);
        if elapsed >= self.duration_ns {
            return self.target;
        }
        // Keep the same fit, palette, and easing at every point in the roll.
        let elapsed = (elapsed as f64 * (FINISH_NS as f64 / self.duration_ns as f64)) as u64;

        let has_clothing = |style: TopStyle| style.color.is_some() || style.bottoms.is_some();
        let shrink = || {
            let progress = smooth(elapsed as f32 / SHRINK_NS as f32);
            interpolate_fit(self.from.style, minimal(self.from.style), progress)
        };
        if !has_clothing(self.target.style) {
            if !has_clothing(self.from.style) {
                return self.target;
            }
            let fade =
                smooth(elapsed.saturating_sub(SHRINK_NS) as f32 / (FINISH_NS - SHRINK_NS) as f32);
            return OutfitAppearance {
                style: shrink(),
                nail_color: blend_color(self.from.nail_color, self.target.nail_color, fade),
                opacity: self.from.opacity * (1.0 - fade),
                ..self.from
            };
        }

        let mut middle = OutfitAppearance {
            style: minimal(TopStyle {
                chest_emblem: self.target.style.chest_emblem
                    || (self.from.style.chest_emblem && self.target.style.color.is_some()),
                ..self.target.style
            }),
            ..self.from
        };
        let skin = self.from.colors[Surface::Skin as usize];
        let intro = !has_clothing(self.from.style) || self.from.opacity == 0.0;
        let grow_start = if intro {
            middle.colors = self.target.colors;
            for fabric in [
                Surface::Fabric,
                Surface::Sock,
                Surface::Shirt,
                Surface::EmblemWhite,
                Surface::EmblemInk,
            ] {
                middle.colors[fabric as usize] = skin;
            }
            if elapsed < FADE_NS {
                middle.opacity = smooth(elapsed as f32 / FADE_NS as f32);
                return middle;
            }
            middle.opacity = 1.0;
            FADE_NS
        } else {
            if elapsed < SHRINK_NS {
                return OutfitAppearance {
                    style: shrink(),
                    ..self.from
                };
            }
            let had_top = self.from.style.color.is_some();
            let had_pants = self.from.style.bottoms.is_some();
            let wants_pants = self.target.style.bottoms.is_some();
            if had_pants && !wants_pants {
                middle.colors[Surface::Fabric as usize] = self.from.colors[Surface::Shirt as usize];
                middle.colors[Surface::Band as usize] =
                    self.from.colors[Surface::ShirtBand as usize];
            }
            for (was_present, fabric, band) in [
                (
                    if wants_pants { had_pants } else { had_top },
                    Surface::Fabric,
                    Surface::Band,
                ),
                (
                    self.from.style.socks.is_some(),
                    Surface::Sock,
                    Surface::SockBand,
                ),
                (had_top, Surface::Shirt, Surface::ShirtBand),
            ] {
                if !was_present {
                    middle.colors[fabric as usize] = skin;
                    middle.colors[band as usize] = self.target.colors[band as usize];
                }
            }
            if !had_top {
                middle.colors[Surface::EmblemWhite as usize] = skin;
                middle.colors[Surface::EmblemInk as usize] = skin;
            }
            SHRINK_NS
        };

        let progress = smooth((elapsed - grow_start) as f32 / (FINISH_NS - grow_start) as f32);
        OutfitAppearance {
            style: interpolate_fit(middle.style, self.target.style, progress),
            colors: std::array::from_fn(|surface| {
                blend_color(
                    middle.colors[surface],
                    self.target.colors[surface],
                    progress,
                )
            }),
            nail_color: blend_color(middle.nail_color, self.target.nail_color, progress),
            opacity: mix(middle.opacity, self.target.opacity, progress),
        }
    }
}

fn minimal(style: TopStyle) -> TopStyle {
    TopStyle {
        left_sleeve: 0.0,
        right_sleeve: 0.0,
        hem: 0.0,
        socks: style.socks.map(|_| 0.0),
        bottoms: style.bottoms.map(|_| BottomStyle::default()),
        ..style
    }
}

fn interpolate_fit(from: TopStyle, to: TopStyle, progress: f32) -> TopStyle {
    TopStyle {
        left_sleeve: mix(from.left_sleeve, to.left_sleeve, progress),
        right_sleeve: mix(from.right_sleeve, to.right_sleeve, progress),
        hem: mix(from.hem, to.hem, progress),
        socks: from.socks.zip(to.socks).map(|(a, b)| mix(a, b, progress)),
        bottoms: from.bottoms.zip(to.bottoms).map(|(a, b)| BottomStyle {
            left_leg: mix(a.left_leg, b.left_leg, progress),
            right_leg: mix(a.right_leg, b.right_leg, progress),
            waist: mix(a.waist, b.waist, progress),
        }),
        ..from
    }
}

fn blend_color(start: [u8; 3], end: [u8; 3], progress: f32) -> [u8; 3] {
    std::array::from_fn(|channel| {
        mix(f32::from(start[channel]), f32::from(end[channel]), progress).round() as u8
    })
}

fn mix(from: f32, to: f32, progress: f32) -> f32 {
    from + (to - from) * progress
}

#[cfg(test)]
mod tests {
    use super::super::ClothingColor;
    use super::*;

    fn outfit(color: ClothingColor) -> TopStyle {
        TopStyle {
            color: Some(color),
            sock_color: Some(color),
            pants_color: Some(color),
            shoe_color: None,
            left_sleeve: 0.8,
            right_sleeve: 0.8,
            hem: 0.6,
            socks: Some(0.8),
            chest_emblem: false,
            bottoms: Some(BottomStyle {
                left_leg: 0.6,
                right_leg: 0.6,
                waist: 0.4,
            }),
        }
    }

    #[test]
    fn longer_roll_retimes_the_existing_fit_and_fade() {
        let skin = OutfitAppearance::from_style(TopStyle::default());
        let clothed = OutfitAppearance::from_style(outfit(ClothingColor::Rose));
        let target = outfit(ClothingColor::Lavender);
        let duration_ns = 2_200_000_000;
        let started_ns = 20;
        for from in [skin, clothed] {
            let normal = OutfitMotion::new(from, target, started_ns);
            let slower = OutfitMotion::with_duration(from, target, started_ns, duration_ns);
            for fifths in [0, 1, 2, 3, 4, 5] {
                assert!(
                    normal.sample(started_ns + FINISH_NS * fifths / 5)
                        == slower.sample(started_ns + duration_ns * fifths / 5)
                );
            }
            assert!(slower.is_active(started_ns + duration_ns - 1));
            assert!(!slower.is_active(started_ns + duration_ns));
        }
    }

    #[test]
    fn first_outfit_fades_in_at_minimal_fit_then_grows_in_color() {
        let skin = OutfitAppearance::from_style(TopStyle::default());
        let target = OutfitAppearance::from_style(outfit(ClothingColor::Lavender));
        let motion = OutfitMotion::new(skin, target.style, 20);

        let start = motion.sample(20);
        assert!(start.style == minimal(target.style));
        assert_eq!(start.opacity, 0.0);
        assert_eq!(start.nail_color, [255; 3]);
        assert_eq!(
            start.colors[Surface::Fabric as usize],
            skin.colors[Surface::Skin as usize]
        );
        for band in [Surface::Band, Surface::SockBand, Surface::ShirtBand] {
            assert_eq!(start.colors[band as usize], target.colors[band as usize]);
        }
        let faded = motion.sample(20 + FADE_NS);
        assert!(faded.style == start.style);
        assert_eq!(faded.opacity, 1.0);

        let grown = motion.sample(20 + (FADE_NS + FINISH_NS) / 2);
        assert_eq!(grown.style.left_sleeve, 0.4);
        assert_eq!(grown.style.right_sleeve, 0.4);
        assert_eq!(grown.nail_color, [221, 215, 249]);
        assert_ne!(grown.colors, start.colors);
        assert_ne!(grown.colors, target.colors);
        let end = motion.sample(20 + FINISH_NS);
        assert!(!motion.is_active(20 + FINISH_NS));
        assert!(end.style == target.style);
        assert_eq!(end.colors, target.colors);
        assert_eq!(end.nail_color, end.colors[Surface::Shirt as usize]);
        assert_eq!(end.nail_color, end.colors[Surface::Sock as usize]);
        assert_eq!(end.opacity, target.opacity);
    }

    #[test]
    fn reroll_retargets_from_current_fit_opacity_and_palette_before_growing() {
        let skin = OutfitAppearance::from_style(TopStyle::default());
        let rose = OutfitMotion::new(skin, outfit(ClothingColor::Rose), 0);
        let sample_time = FADE_NS / 2;
        let current = rose.sample(sample_time);
        let target = OutfitAppearance::from_style(outfit(ClothingColor::Mint));
        let motion = OutfitMotion::new(current, target.style, sample_time);

        let start = motion.sample(sample_time);
        assert!(start.style == current.style);
        assert_eq!(start.colors, current.colors);
        assert_eq!(start.nail_color, current.nail_color);
        assert_eq!(start.opacity, current.opacity);
        let middle = motion.sample(sample_time + SHRINK_NS);
        assert!(motion.is_active(sample_time + SHRINK_NS));
        assert_eq!(middle.style.left_sleeve, 0.0);
        assert_eq!(middle.colors, current.colors);
        assert_eq!(middle.opacity, current.opacity);

        let grown = motion.sample(sample_time + (SHRINK_NS + FINISH_NS) / 2);
        assert_eq!(grown.style.left_sleeve, 0.4);
        assert!(grown.opacity > current.opacity);
        assert_ne!(grown.colors, current.colors);
        let end = motion.sample(sample_time + FINISH_NS);
        assert!(end.style == target.style);
        assert_eq!(end.colors, target.colors);
        assert_eq!(end.opacity, 1.0);

        let moving_time = (FADE_NS + FINISH_NS) / 2;
        let moving = rose.sample(moving_time);
        let motion = OutfitMotion::new(moving, target.style, moving_time);
        let shrinking = motion.sample(moving_time + SHRINK_NS / 2);
        assert_eq!(shrinking.style.left_sleeve, 0.2);
        assert_eq!(shrinking.style.right_sleeve, 0.2);
        assert_eq!(shrinking.colors, moving.colors);
        assert_eq!(shrinking.nail_color, moving.nail_color);
        assert_eq!(
            motion.sample(moving_time + FINISH_NS).nail_color,
            ClothingColor::Mint.rgb()
        );
    }

    #[test]
    fn returning_from_saiyajin_shrinks_and_fades_to_the_original_appearance() {
        let style = TopStyle {
            chest_emblem: true,
            ..outfit(ClothingColor::SaiyajinOrange)
        };
        let current = OutfitAppearance::from_style(style);
        let original = TopStyle::default();
        let motion = OutfitMotion::new(current, original, 0);

        assert!(motion.sample(0) == current);
        let shrunk = motion.sample(SHRINK_NS);
        assert!(shrunk.style == minimal(style));
        assert_eq!(shrunk.opacity, 1.0);
        let fading = motion.sample((SHRINK_NS + FINISH_NS) / 2);
        assert!(fading.style.chest_emblem);
        assert_eq!(fading.opacity, 0.5);
        assert_ne!(fading.nail_color, current.nail_color);
        assert!(motion.sample(FINISH_NS) == OutfitAppearance::from_style(original));
    }
}
