use trueos::ui4_scene::{Error, Frame, MenuEntry};

use crate::top::outfit_motion::OutfitMotion;
use crate::top::{
    BottomStyle, ClothingColor, OutfitAppearance, Surface, TopStyle, space_sock_length,
};

const SAIYAJIN_OUTFIT_DURATION_NS: u64 = 2_200_000_000;

#[derive(Default)]
pub(super) struct TopControls {
    pub(super) style: TopStyle,
    invocation: Option<(u64, TopStyle)>,
    motion: Option<OutfitMotion>,
}

impl TopControls {
    pub(super) fn new(frame: &mut Frame) -> Result<Self, Error> {
        frame.register_dynamic_context_menu()?;
        Ok(Self::default())
    }

    pub(super) fn tick(&mut self, frame: &mut Frame) -> Result<(), Error> {
        while let Some(event) = frame.take_dynamic_context_menu_event()? {
            if event.closed.is_none() {
                let style = self.style;
                let resolved = with_entries(style, |entries| {
                    frame.resolve_context_menu(event.serial, entries)
                })?;
                self.invocation = resolved.then_some((event.serial, style));
            } else if let Some((serial, style)) = self.invocation
                && serial == event.serial
            {
                self.invocation = None;
                if style.bottoms.is_some() == self.style.bottoms.is_some() {
                    let prior = self.style;
                    with_entries(style, |entries| event.dispatch(entries, &mut self.style));
                    if prior != self.style {
                        self.motion = None;
                    }
                }
            }
        }
        Ok(())
    }

    pub(super) fn roll_full_outfit(&mut self, current: OutfitAppearance, now_ns: u64) {
        let style = rolled_full_outfit(trueos::rng::u64(), self.style.shoe_color);
        self.restore_outfit(current, style, now_ns);
    }

    pub(super) fn roll_saiyajin_outfit(&mut self, current: OutfitAppearance, now_ns: u64) {
        let style = TopStyle {
            color: Some(ClothingColor::SaiyajinOrange),
            sock_color: Some(ClothingColor::SaiyajinNavy),
            pants_color: Some(ClothingColor::SaiyajinOrange),
            chest_emblem: true,
            ..rolled_full_outfit(trueos::rng::u64(), self.style.shoe_color)
        };
        self.style = style;
        self.motion = Some(OutfitMotion::with_duration(
            current,
            style,
            now_ns,
            SAIYAJIN_OUTFIT_DURATION_NS,
        ));
    }

    pub(super) fn restore_outfit(
        &mut self,
        current: OutfitAppearance,
        style: TopStyle,
        now_ns: u64,
    ) {
        self.style = style;
        self.motion = Some(OutfitMotion::new(current, style, now_ns));
    }

    pub(super) fn appearance(&self, now_ns: u64) -> (OutfitAppearance, bool) {
        if let Some(motion) = &self.motion
            && motion.is_active(now_ns)
        {
            let mut appearance = motion.sample(now_ns);
            appearance.style.shoe_color = self.style.shoe_color;
            appearance.colors[Surface::Shoe as usize] = appearance.style.albedo(Surface::Shoe);
            (appearance, true)
        } else {
            (OutfitAppearance::from_style(self.style), false)
        }
    }

    pub(super) fn key(&mut self, key: char) {
        if matches!(key, 'b' | 'B') {
            self.style.shoe_color =
                Some(next_pastel(self.style.shoe_color).unwrap_or(ClothingColor::PASTELS[0]));
            return;
        }
        let prior = self.style;
        if matches!(key, 't' | 'T') {
            if let Some(color) = next_pastel(self.style.color) {
                choose_pastel(&mut self.style, color);
            } else {
                clear_outfit(&mut self.style);
            }
        } else if self.style.bottoms.is_some() || self.style.color.is_some() {
            match key {
                '[' => adjust_left::<-10>(&mut self.style),
                ']' => adjust_left::<10>(&mut self.style),
                '{' => adjust_right::<-10>(&mut self.style),
                '}' => adjust_right::<10>(&mut self.style),
                '-' => adjust_height::<-10>(&mut self.style),
                '=' => adjust_height::<10>(&mut self.style),
                _ => (),
            }
        }
        if prior != self.style {
            self.motion = None;
        }
    }

    pub(super) fn title(&self, base: &str, samples: u8) -> String {
        let sampling = match samples {
            2 => " · 2× MSAA",
            4 => " · 4× MSAA",
            _ => "",
        };
        if let Some(bottoms) = self.style.bottoms {
            if let Some(color) = self.style.color {
                let socks = self.style.socks.map_or_else(String::new, |length| {
                    format!(" · Socks {}%", percentage(length))
                });
                return format!(
                    "{base}{sampling} · {} · Sleeves {}%, hem {}% · Legs {}/{}%, waist {}%{socks}",
                    color.name(),
                    percentage(self.style.left_sleeve),
                    percentage(self.style.hem),
                    percentage(bottoms.left_leg),
                    percentage(bottoms.right_leg),
                    percentage(bottoms.waist),
                );
            }
            let socks = self
                .style
                .socks
                .zip(self.style.sock_color)
                .map_or_else(String::new, |(length, color)| {
                    format!(" · {} socks {}%", color.name(), percentage(length))
                });
            return format!(
                "{base}{sampling} · Black pants · Legs {}/{}% · Waist {}%{socks}",
                percentage(bottoms.left_leg),
                percentage(bottoms.right_leg),
                percentage(bottoms.waist),
            );
        }
        match self.style.color {
            Some(color) => {
                let socks = self.style.socks.map_or_else(String::new, |length| {
                    format!(" · Socks {}%", percentage(length))
                });
                format!(
                    "{base}{sampling} · {} top · Left sleeve {}% · Right sleeve {}% · Hem {}%{socks}",
                    color.name(),
                    percentage(self.style.left_sleeve),
                    percentage(self.style.right_sleeve),
                    percentage(self.style.hem),
                )
            }
            None => format!(
                "{base}{sampling} · Tab camera · 1 Butterfly · 2 Saiyajin · Space outfit · Right-click menu"
            ),
        }
    }
}

fn with_entries<T>(
    style: TopStyle,
    use_entries: impl FnOnce(&[MenuEntry<'_, TopStyle>]) -> T,
) -> T {
    let heading = match (style.bottoms, style.color) {
        (Some(bottoms), color) => {
            let label = color.map_or_else(
                || "Black".to_owned(),
                |color| {
                    let pants = if style.chest_emblem {
                        "Orange pants"
                    } else if style.pants_color.is_some() {
                        "Dark pants"
                    } else {
                        "Black pants"
                    };
                    format!("{} · {pants}", color.name())
                },
            );
            format!(
                "{label}  L{} R{} W{}",
                percentage(bottoms.left_leg),
                percentage(bottoms.right_leg),
                percentage(bottoms.waist),
            )
        }
        (None, Some(color)) => format!(
            "{}  L{} R{} H{}",
            color.name(),
            percentage(style.left_sleeve),
            percentage(style.right_sleeve),
            percentage(style.hem),
        ),
        (None, None) => "Clothing".to_owned(),
    };
    let mut entries = Vec::from([
        MenuEntry::disabled(&heading),
        MenuEntry::new("Original", clear_outfit),
    ]);
    if style.bottoms.is_none() {
        entries.push(MenuEntry::new("Random pastel outfit", roll_pastel_outfit));
    }
    if matches!(
        (style.bottoms, style.color),
        (None, None) | (Some(_), Some(_))
    ) {
        entries.push(MenuEntry::new("Black bottoms and socks", select_bottoms));
    }
    let choices: [fn(&mut TopStyle); ClothingColor::PASTELS.len()] = [
        select_color::<0>,
        select_color::<1>,
        select_color::<2>,
        select_color::<3>,
        select_color::<4>,
        select_color::<5>,
        select_color::<6>,
        select_color::<7>,
    ];
    for (color, select) in ClothingColor::PASTELS.into_iter().zip(choices) {
        if style.bottoms.is_some() || style.color != Some(color) {
            entries.push(MenuEntry::new(color.name(), select));
        }
    }
    if let Some(bottoms) = style.bottoms {
        entries.extend([
            adjustment(
                "Shorten left leg  [",
                bottoms.left_leg > 0.0,
                adjust_left::<-10>,
            ),
            adjustment(
                "Lengthen left leg  ]",
                bottoms.left_leg < 1.0,
                adjust_left::<10>,
            ),
            adjustment(
                "Shorten right leg  {",
                bottoms.right_leg > 0.0,
                adjust_right::<-10>,
            ),
            adjustment(
                "Lengthen right leg  }",
                bottoms.right_leg < 1.0,
                adjust_right::<10>,
            ),
            adjustment("Lower waist  -", bottoms.waist > 0.0, adjust_height::<-10>),
            adjustment("Raise waist  =", bottoms.waist < 1.0, adjust_height::<10>),
        ]);
    } else if style.color.is_some() {
        entries.extend([
            adjustment(
                "Shorten left sleeve  [",
                style.left_sleeve > 0.0,
                adjust_left::<-10>,
            ),
            adjustment(
                "Lengthen left sleeve  ]",
                style.left_sleeve < 1.0,
                adjust_left::<10>,
            ),
            adjustment(
                "Shorten right sleeve  {",
                style.right_sleeve > 0.0,
                adjust_right::<-10>,
            ),
            adjustment(
                "Lengthen right sleeve  }",
                style.right_sleeve < 1.0,
                adjust_right::<10>,
            ),
            adjustment("Raise hem  -", style.hem > 0.0, adjust_height::<-10>),
            adjustment("Lower hem  =", style.hem < 1.0, adjust_height::<10>),
        ]);
    }
    use_entries(&entries)
}

fn adjustment(label: &str, enabled: bool, action: fn(&mut TopStyle)) -> MenuEntry<'_, TopStyle> {
    if enabled {
        MenuEntry::new(label, action)
    } else {
        MenuEntry::disabled(label)
    }
}

fn select_color<const INDEX: usize>(style: &mut TopStyle) {
    choose_pastel(style, ClothingColor::PASTELS[INDEX]);
}

fn next_pastel(current: Option<ClothingColor>) -> Option<ClothingColor> {
    let index = current
        .and_then(|color| {
            ClothingColor::PASTELS
                .iter()
                .position(|&entry| entry == color)
        })
        .map_or(0, |index| index + 1);
    ClothingColor::PASTELS.get(index).copied()
}

fn choose_pastel(style: &mut TopStyle, color: ClothingColor) {
    if style.bottoms.take().is_some() {
        style.socks = None;
    }
    style.sock_color = None;
    style.pants_color = None;
    style.color = Some(color);
    style.chest_emblem = false;
}

fn select_bottoms(style: &mut TopStyle) {
    let roll = trueos::rng::u64();
    let colors = ClothingColor::PASTELS.len() as u64;
    let socks = style.socks.unwrap_or((roll / colors % 11) as f32 / 10.0);
    let sock_color = style
        .sock_color
        .or(style.color)
        .unwrap_or(ClothingColor::PASTELS[(roll % colors) as usize]);
    style.color = None;
    style.socks = Some(socks);
    style.sock_color = Some(sock_color);
    style.pants_color = None;
    style.bottoms = Some(BottomStyle::default());
    style.chest_emblem = false;
}

fn roll_pastel_outfit(style: &mut TopStyle) {
    *style = TopStyle {
        shoe_color: style.shoe_color,
        ..rolled_top(&mut trueos::rng::u64())
    };
}

fn rolled_full_outfit(mut roll: u64, shoe_color: Option<ClothingColor>) -> TopStyle {
    let mut style = rolled_top(&mut roll);
    let leg = roll_length(&mut roll);
    let bottoms = BottomStyle {
        left_leg: leg,
        right_leg: leg,
        waist: roll_length(&mut roll),
    };
    style.socks = style.socks.map(|length| space_sock_length(length, bottoms));
    style.sock_color = style.color;
    style.pants_color = if roll % 4 == 0 { style.color } else { None };
    style.bottoms = Some(bottoms);
    style.shoe_color = shoe_color;
    style
}

fn rolled_top(roll: &mut u64) -> TopStyle {
    let colors = ClothingColor::PASTELS.len() as u64;
    let color = ClothingColor::PASTELS[(*roll % colors) as usize];
    *roll /= colors;
    let sleeves = roll_length(roll);
    TopStyle {
        color: Some(color),
        left_sleeve: sleeves,
        right_sleeve: sleeves,
        hem: roll_length(roll),
        socks: Some(roll_length(roll)),
        ..TopStyle::default()
    }
}

fn roll_length(roll: &mut u64) -> f32 {
    let length = (*roll % 11) as f32 / 10.0;
    *roll /= 11;
    length
}

fn clear_outfit(style: &mut TopStyle) {
    style.color = None;
    style.socks = None;
    style.sock_color = None;
    style.pants_color = None;
    style.bottoms = None;
    style.chest_emblem = false;
}

fn percentage(length: f32) -> i32 {
    (length * 100.0).round() as i32
}

fn adjust(length: &mut f32, step: i32) {
    *length = (percentage(*length) + step).clamp(0, 100) as f32 / 100.0;
}

fn adjust_left<const STEP: i32>(style: &mut TopStyle) {
    let length = style
        .bottoms
        .as_mut()
        .map_or(&mut style.left_sleeve, |bottoms| &mut bottoms.left_leg);
    adjust(length, STEP);
}

fn adjust_right<const STEP: i32>(style: &mut TopStyle) {
    let length = style
        .bottoms
        .as_mut()
        .map_or(&mut style.right_sleeve, |bottoms| &mut bottoms.right_leg);
    adjust(length, STEP);
}

fn adjust_height<const STEP: i32>(style: &mut TopStyle) {
    let length = style
        .bottoms
        .as_mut()
        .map_or(&mut style.hem, |bottoms| &mut bottoms.waist);
    adjust(length, STEP);
}
