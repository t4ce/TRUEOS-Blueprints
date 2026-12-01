use glam::Vec3;
use hair::contour::skin_color;

pub(crate) use hair::contour::{MAX_LEVEL as MAX_CONTOUR_LEVEL, next_level as next_contour_level};
pub(crate) const DEFAULT_CONTOUR_LEVEL: u8 = 3;

pub(crate) fn contour_color(level: u8) -> Vec3 {
    Vec3::from_array(skin_color(level).map(f32::from)) / 255.0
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
