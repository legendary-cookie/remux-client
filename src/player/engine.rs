//! What the player plays, as the server gives it (Remux's `player/engine.rs`, the types; the
//! engine itself is NSH's `video` element, `pages/player.rs`).

/// How a stream reaches the player.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum StreamKind {
    /// The file itself, as one request.
    Direct,
    /// An HLS playlist the server transcodes into.
    Hls,
}

/// A subtitle of a version: a text one the server delivers as WebVTT, or a picture one (such as
/// PGS), which the server has to burn into the video, so that picking it asks for another stream.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SubtitleTrack {
    /// The stream's index in its source.
    pub index: i64,
    pub label: String,
    pub language: Option<String>,
    /// Where the WebVTT is; empty for a burned one, and for a picture one the player draws from
    /// the file itself.
    pub url: String,
    pub burned: bool,
    /// The codec of the stream, as the server names it.
    pub codec: String,
}

/// How the video picture fits inside the player viewport.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AspectMode {
    /// Preserve the video's aspect ratio inside the viewport (letterbox/pillarbox).
    #[default]
    Fit,
    /// Fill the viewport by cropping the overhanging edges.
    Fill,
    /// Zoom into the picture slightly beyond the natural frame.
    Zoom,
}

impl AspectMode {
    pub fn next(self) -> Self {
        match self {
            Self::Fit => Self::Fill,
            Self::Fill => Self::Zoom,
            Self::Zoom => Self::Fit,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Fit => "Fit",
            Self::Fill => "Fill",
            Self::Zoom => "Zoom",
        }
    }

    pub fn prop_value(self) -> &'static str {
        match self {
            Self::Fit => "fit",
            Self::Fill => "fill",
            Self::Zoom => "zoom",
        }
    }

    #[cfg_attr(not(any(target_os = "windows", target_os = "macos", target_os = "linux")), allow(dead_code))]
    pub fn from_prop(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "fill" => Self::Fill,
            "zoom" => Self::Zoom,
            _ => Self::Fit,
        }
    }

    /// Returns `(panscan, video-zoom)` property strings for libmpv.
    #[cfg_attr(not(any(target_os = "windows", target_os = "macos", target_os = "linux")), allow(dead_code))]
    pub fn mpv_props(self) -> (&'static str, &'static str) {
        match self {
            Self::Fit => ("0", "0"),
            Self::Fill => ("1", "0"),
            Self::Zoom => ("0", "0.2"),
        }
    }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    pub fn web_object_fit(self) -> &'static str {
        match self {
            Self::Fit => "contain",
            Self::Fill | Self::Zoom => "cover",
        }
    }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    pub fn web_transform(self) -> &'static str {
        match self {
            Self::Fit | Self::Fill => "",
            Self::Zoom => "scale(1.15)",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aspect_mode_cycles_and_maps_engine_properties() {
        assert_eq!(AspectMode::default(), AspectMode::Fit);
        assert_eq!(AspectMode::Fit.next(), AspectMode::Fill);
        assert_eq!(AspectMode::Fill.next(), AspectMode::Zoom);
        assert_eq!(AspectMode::Zoom.next(), AspectMode::Fit);

        assert_eq!(AspectMode::Fit.label(), "Fit");
        assert_eq!(AspectMode::Fill.label(), "Fill");
        assert_eq!(AspectMode::Zoom.label(), "Zoom");

        assert_eq!(AspectMode::Fit.prop_value(), "fit");
        assert_eq!(AspectMode::Fill.prop_value(), "fill");
        assert_eq!(AspectMode::Zoom.prop_value(), "zoom");

        assert_eq!(AspectMode::from_prop("fit"), AspectMode::Fit);
        assert_eq!(AspectMode::from_prop("FILL"), AspectMode::Fill);
        assert_eq!(AspectMode::from_prop("zoom"), AspectMode::Zoom);
        assert_eq!(AspectMode::from_prop("unknown"), AspectMode::Fit);

        assert_eq!(AspectMode::Fit.mpv_props(), ("0", "0"));
        assert_eq!(AspectMode::Fill.mpv_props(), ("1", "0"));
        assert_eq!(AspectMode::Zoom.mpv_props(), ("0", "0.2"));

        assert_eq!(AspectMode::Fit.web_object_fit(), "contain");
        assert_eq!(AspectMode::Fill.web_object_fit(), "cover");
        assert_eq!(AspectMode::Zoom.web_object_fit(), "cover");
        assert_eq!(AspectMode::Fit.web_transform(), "");
        assert_eq!(AspectMode::Fill.web_transform(), "");
        assert_eq!(AspectMode::Zoom.web_transform(), "scale(1.15)");
    }
}
