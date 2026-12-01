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
            Self::None => Self::InvertedHull,
            Self::InvertedHull => Self::SelectiveContour,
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
