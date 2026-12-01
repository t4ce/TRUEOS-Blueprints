use glam::Vec3;
use hair::SKIN_SRGB;

const CONTOUR_BRIGHTNESS: [f32; 5] = [0.50, 0.62, 0.75, 0.87, 1.0];
pub(crate) const CONTOUR_LEVELS: u8 = CONTOUR_BRIGHTNESS.len() as u8;
pub(crate) const DEFAULT_CONTOUR_LEVEL: u8 = 3;

pub(crate) fn next_contour_level(level: u8) -> u8 {
    level % CONTOUR_LEVELS + 1
}

pub(crate) fn contour_color(level: u8) -> Vec3 {
    let brightness = CONTOUR_BRIGHTNESS[usize::from(level - 1)];
    Vec3::from_array(SKIN_SRGB.map(f32::from)) * (brightness / 255.0)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ContourSmoothing {
    AngleFade,
    SoftStroke,
    Combined,
}

impl ContourSmoothing {
    pub(crate) fn next(self) -> Self {
        match self {
            Self::AngleFade => Self::SoftStroke,
            Self::SoftStroke => Self::Combined,
            Self::Combined => Self::AngleFade,
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::AngleFade => "Angle fade",
            Self::SoftStroke => "Soft stroke",
            Self::Combined => "Combined",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutlineMode {
    None,
    InvertedHull,
    SelectiveContour,
    SoftSilhouette,
}

impl OutlineMode {
    pub(crate) fn next(self) -> Self {
        match self {
            Self::None | Self::InvertedHull => Self::SelectiveContour,
            Self::SelectiveContour => Self::SoftSilhouette,
            Self::SoftSilhouette => Self::None,
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::InvertedHull => "Inverted hull",
            Self::SelectiveContour => "Selective contour",
            Self::SoftSilhouette => "Soft silhouette",
        }
    }
}
