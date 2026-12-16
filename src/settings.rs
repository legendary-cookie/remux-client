//! The user's settings, kept in NSH's storage and the same everywhere in the app.

use nsh_core::prelude::*;
use nsh_core::storage::Storage;
use serde::{Deserialize, Serialize};

const SETTINGS_KEY: &str = "settings";

fn default_true() -> bool {
    true
}

fn default_seek_step() -> u32 {
    10
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(default)]
pub struct Settings {
    /// Hide items that have been watched.
    pub filter_watched: bool,
    /// Not to show HDR as HDR, where the screen can: the server then makes it SDR.
    pub hdr_off: bool,
    /// Tell the server how fast the line to it is, so it picks the versions of a title that fit.
    pub auto_quality: bool,
    /// Android: not to send Dolby audio to the output as it is (passthrough), but to decode it,
    /// so the volume works.
    pub passthrough_off: bool,
    /// How the subtitles look.
    pub subtitles: SubtitleStyle,
    /// The TV's layout or the others' (as the app starts).
    pub layout: Layout,
    /// Downloads also over mobile data, not only over Wi-Fi.
    pub downloads_on_mobile_data: bool,
    /// Immediately play the top-ranked version instead of opening the version picker sheet.
    pub auto_play_best: bool,
    /// Automatically fail over to the next version in the queue when playback fails.
    #[serde(default = "default_true")]
    pub auto_failover: bool,
    /// Automatically skip intro segments when detected.
    pub auto_skip_intro: bool,
    /// Automatically skip recap segments when detected.
    pub auto_skip_recap: bool,
    /// Automatically skip outro/credits segments when detected.
    pub auto_skip_outro: bool,
    /// Automatically skip commercial segments when detected.
    pub auto_skip_commercial: bool,
    /// Optional cap on streaming bitrate in Mbps.
    pub max_bitrate_mbps: Option<u32>,
    /// Show the playback diagnostics / stats overlay.
    pub stats_overlay: bool,
    /// Custom HTTP headers to send with API requests to [`Self::custom_headers_origin`].
    pub custom_headers: Vec<(String, String)>,
    /// Normalized `"scheme://host:port"` origin that [`Self::custom_headers`] are bound to.
    #[serde(default)]
    pub custom_headers_origin: Option<String>,
    /// Android TV: match display refresh rate to the video's frame rate.
    #[serde(default)]
    pub match_frame_rate: bool,
    /// Show the household profile picker on launch when more than one account is saved.
    #[serde(default)]
    pub profile_picker_on_launch: bool,
    /// Minutes of idle time before starting the ambient screensaver (`None` = off).
    #[serde(default)]
    pub screensaver_minutes: Option<u32>,
    /// Seek jump step in seconds for seek keys and controls.
    #[serde(default = "default_seek_step")]
    pub seek_step_secs: u32,
    /// Preferred quality preset for offline downloads (`Original` = direct file).
    #[serde(default)]
    pub download_quality: DownloadQuality,
    /// Automatically remove completed local downloads once an item finishes or is marked watched.
    #[serde(default)]
    pub auto_delete_watched_downloads: bool,
    /// Number of upcoming unwatched episodes to automatically download after finishing an episode (`0` = off).
    #[serde(default)]
    pub smart_download_next_episodes: u32,
    /// Active UI color theme preset (applied live via NSH design tokens).
    #[serde(default)]
    pub theme_preset: crate::ui::themes::ThemePreset,
    /// Optional accent color override layered over [`Self::theme_preset`].
    #[serde(default)]
    pub accent_preset: crate::ui::themes::AccentPreset,
    /// UI font family applied to `--font-sans`.
    #[serde(default)]
    pub font_family: crate::ui::themes::FontFamily,
    /// Global UI font size multiplier.
    #[serde(default)]
    pub font_scale: crate::ui::themes::FontScale,
    /// Corner radius style applied to `--radius`.
    #[serde(default)]
    pub corner_style: crate::ui::themes::CornerStyle,
    /// Poster card density in grids and shelves.
    #[serde(default)]
    pub card_density: crate::ui::themes::CardDensity,
    /// Moonfin / Home Screen Sections: show the featured hero banner on Home.
    #[serde(default = "default_true")]
    pub show_home_hero: bool,
    /// Moonfin / Home Screen Sections: show the "Recommended for You" row on Home.
    #[serde(default = "default_true")]
    pub show_home_recommendations: bool,
    /// Moonfin / Home Screen Sections: show the "Watch History" row on Home.
    #[serde(default = "default_true")]
    pub show_home_watch_history: bool,
    /// Moonfin / Home Screen Sections: show "Continue Watching" on Home.
    #[serde(default = "default_true")]
    pub show_home_continue_watching: bool,
    /// Show Streaming Service Hubs on Discover.
    #[serde(default = "default_true")]
    pub show_streaming_hubs: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            filter_watched: false,
            hdr_off: false,
            auto_quality: false,
            passthrough_off: false,
            subtitles: SubtitleStyle::default(),
            layout: Layout::default(),
            downloads_on_mobile_data: false,
            auto_play_best: false,
            auto_failover: true,
            auto_skip_intro: false,
            auto_skip_recap: false,
            auto_skip_outro: false,
            auto_skip_commercial: false,
            max_bitrate_mbps: None,
            stats_overlay: false,
            custom_headers: Vec::new(),
            custom_headers_origin: None,
            match_frame_rate: false,
            profile_picker_on_launch: false,
            screensaver_minutes: None,
            seek_step_secs: default_seek_step(),
            download_quality: DownloadQuality::default(),
            auto_delete_watched_downloads: false,
            smart_download_next_episodes: 0,
            theme_preset: crate::ui::themes::ThemePreset::default(),
            accent_preset: crate::ui::themes::AccentPreset::default(),
            font_family: crate::ui::themes::FontFamily::default(),
            font_scale: crate::ui::themes::FontScale::default(),
            corner_style: crate::ui::themes::CornerStyle::default(),
            card_density: crate::ui::themes::CardDensity::default(),
            show_home_hero: true,
            show_home_recommendations: true,
            show_home_watch_history: true,
            show_home_continue_watching: true,
            show_streaming_hubs: true,
        }
    }
}

/// Quality preset for offline downloads: original file or server-transcoded cap.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DownloadQuality {
    #[default]
    Original,
    Hd1080,
    Hd720,
    Sd480,
}

impl DownloadQuality {
    pub const ALL: [Self; 4] = [Self::Original, Self::Hd1080, Self::Hd720, Self::Sd480];

    pub fn label(self) -> &'static str {
        match self {
            Self::Original => "Original",
            Self::Hd1080 => "1080p HD (12 Mbps)",
            Self::Hd720 => "720p HD (6 Mbps)",
            Self::Sd480 => "480p SD (3 Mbps)",
        }
    }

    pub fn max_bitrate_bps(self) -> Option<i32> {
        match self {
            Self::Original => None,
            Self::Hd1080 => Some(12_000_000),
            Self::Hd720 => Some(6_000_000),
            Self::Sd480 => Some(3_000_000),
        }
    }

    pub fn max_height(self) -> Option<i32> {
        match self {
            Self::Original => None,
            Self::Hd1080 => Some(1080),
            Self::Hd720 => Some(720),
            Self::Sd480 => Some(480),
        }
    }
}

/// The app's layout: the TV's (seen from a couch: larger, the remote's menu) or the standard one,
/// which follows the window (a phone's, a tablet's, a desktop's). Automatic: the TV's on an Android TV, in Steam's Game
/// Mode, and on a screen that is a TV (`screen`). Read once, as the app starts.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Layout {
    #[default]
    Automatic,
    Tv,
    /// Kept as "Desktop" by the first builds that had the setting.
    #[serde(alias = "Desktop")]
    Standard,
}

impl Layout {
    pub const ALL: [Self; 3] = [Self::Automatic, Self::Standard, Self::Tv];

    pub fn name(self) -> &'static str {
        match self {
            Self::Automatic => "Automatic",
            Self::Tv => "TV",
            Self::Standard => "Standard",
        }
    }
}

/// How text subtitles look, in every player: the app draws them on Android and the web, mpv
/// on a Mac and Linux (`player/subtitle_style.rs`). The default is the look they always had.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Default)]
#[serde(default)]
pub struct SubtitleStyle {
    pub size: SubtitleSize,
    pub color: SubtitleColor,
    pub edge: SubtitleEdge,
    pub height: SubtitleHeight,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SubtitleSize {
    Small,
    #[default]
    Normal,
    Large,
    ExtraLarge,
}

impl SubtitleSize {
    pub const ALL: [Self; 4] = [Self::Small, Self::Normal, Self::Large, Self::ExtraLarge];

    /// How much larger than normal.
    pub fn scale(self) -> f32 {
        match self {
            Self::Small => 0.75,
            Self::Normal => 1.0,
            Self::Large => 1.3,
            Self::ExtraLarge => 1.6,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Small => "Small",
            Self::Normal => "Normal",
            Self::Large => "Large",
            Self::ExtraLarge => "Extra large",
        }
    }

    /// One step smaller or larger, if there is one.
    pub fn step(self, by: i32) -> Option<Self> {
        let at = Self::ALL.iter().position(|size| *size == self)? as i32 + by;
        usize::try_from(at).ok().and_then(|at| Self::ALL.get(at).copied())
    }
}

/// The colour of the letters: the user's choice, so data rather than the theme's.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SubtitleColor {
    #[default]
    White,
    Yellow,
    Cyan,
    Green,
}

impl SubtitleColor {
    pub const ALL: [Self; 4] = [Self::White, Self::Yellow, Self::Cyan, Self::Green];

    /// As `0xRRGGBB`.
    pub fn rgb(self) -> u32 {
        match self {
            Self::White => 0xFFFFFF,
            Self::Yellow => 0xFFEB3B,
            Self::Cyan => 0x4DD0E1,
            Self::Green => 0x7CE38B,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::White => "White",
            Self::Yellow => "Yellow",
            Self::Cyan => "Cyan",
            Self::Green => "Green",
        }
    }
}

/// What sets the letters off from the picture.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SubtitleEdge {
    /// A black edge around every letter.
    #[default]
    Outline,
    /// A soft shadow below.
    Shadow,
    /// A dark box behind the text, at this opacity (percent).
    Box(u8),
}

impl SubtitleEdge {
    pub const ALL: [Self; 5] = [Self::Outline, Self::Shadow, Self::Box(50), Self::Box(75), Self::Box(100)];

    pub fn name(self) -> String {
        match self {
            Self::Outline => "Outline".to_owned(),
            Self::Shadow => "Shadow".to_owned(),
            Self::Box(100) => "Solid box".to_owned(),
            Self::Box(opacity) => format!("Box, {opacity}%"),
        }
    }
}

/// How high above the bottom of the picture.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SubtitleHeight {
    Low,
    #[default]
    Normal,
    High,
}

impl SubtitleHeight {
    pub const ALL: [Self; 3] = [Self::Low, Self::Normal, Self::High];

    pub fn name(self) -> &'static str {
        match self {
            Self::Low => "Low",
            Self::Normal => "Normal",
            Self::High => "High",
        }
    }
}

/// What is kept in the signal: whether it was read from storage yet.
#[derive(Clone, PartialEq, Default)]
struct Loaded(Option<Settings>);

/// The settings (tracked where they are read).
pub fn settings() -> Settings {
    let loaded = global::<Loaded>();
    if let Some(settings) = loaded.with_untracked(|loaded| loaded.0.clone()) {
        return loaded.with(|loaded| loaded.0.clone()).unwrap_or(settings);
    }
    let settings = Storage::get_item(SETTINGS_KEY)
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    loaded.set(Loaded(Some(settings)));
    loaded.with(|loaded| loaded.0.clone()).unwrap_or_default()
}

/// Changes the settings, and keeps them.
pub fn update(change: impl FnOnce(&mut Settings)) {
    let mut next = untracked(settings);
    change(&mut next);
    if let Ok(text) = serde_json::to_string(&next) {
        let _ = Storage::set_item(SETTINGS_KEY, text);
    }
    global::<Loaded>().set(Loaded(Some(next)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_layout_kept_as_desktop_is_standard() {
        let settings: Settings = serde_json::from_str(r#"{"layout":"Desktop"}"#).unwrap();
        assert_eq!(settings.layout, Layout::Standard);
        assert_eq!(serde_json::to_string(&Layout::Standard).unwrap(), r#""Standard""#);
    }

    #[test]
    fn old_settings_json_upgrades_with_auto_failover_enabled() {
        let legacy = r#"{"filter_watched":true,"hdr_off":false,"layout":"Tv"}"#;
        let settings: Settings = serde_json::from_str(legacy).unwrap();
        assert!(settings.filter_watched);
        assert_eq!(settings.layout, Layout::Tv);
        assert!(settings.auto_failover);
        assert!(!settings.auto_play_best);
        assert!(!settings.auto_skip_intro);
        assert!(!settings.auto_skip_recap);
        assert!(!settings.auto_skip_outro);
        assert!(!settings.auto_skip_commercial);
        assert_eq!(settings.max_bitrate_mbps, None);
        assert!(!settings.stats_overlay);
        assert!(settings.custom_headers.is_empty());
        assert_eq!(settings.custom_headers_origin, None);
        assert!(!settings.match_frame_rate);
        assert!(!settings.profile_picker_on_launch);
        assert_eq!(settings.screensaver_minutes, None);
        assert_eq!(settings.seek_step_secs, 10);
        assert_eq!(settings.download_quality, DownloadQuality::Original);
        assert!(!settings.auto_delete_watched_downloads);
        assert_eq!(settings.smart_download_next_episodes, 0);

        // Explicit false overrides default_true, and full round-trip preserves values.
        let mut custom = Settings::default();
        assert!(custom.auto_failover);
        assert_eq!(custom.seek_step_secs, 10);
        custom.auto_failover = false;
        custom.auto_play_best = true;
        custom.max_bitrate_mbps = Some(40);
        custom.custom_headers = vec![("X-Custom".to_owned(), "1".to_owned())];
        custom.custom_headers_origin = Some("https://media.example:443".to_owned());
        custom.match_frame_rate = true;
        custom.profile_picker_on_launch = true;
        custom.screensaver_minutes = Some(15);
        custom.seek_step_secs = 30;
        custom.download_quality = DownloadQuality::Hd720;
        custom.auto_delete_watched_downloads = true;
        custom.smart_download_next_episodes = 3;
        let json = serde_json::to_string(&custom).unwrap();
        let round_tripped: Settings = serde_json::from_str(&json).unwrap();
        assert_eq!(round_tripped, custom);
    }

    #[test]
    fn download_quality_presets_expose_expected_limits() {
        assert_eq!(DownloadQuality::default(), DownloadQuality::Original);
        assert_eq!(DownloadQuality::Original.label(), "Original");
        assert_eq!(DownloadQuality::Original.max_bitrate_bps(), None);
        assert_eq!(DownloadQuality::Original.max_height(), None);

        assert_eq!(DownloadQuality::Hd1080.max_bitrate_bps(), Some(12_000_000));
        assert_eq!(DownloadQuality::Hd1080.max_height(), Some(1080));

        assert_eq!(DownloadQuality::Hd720.max_bitrate_bps(), Some(6_000_000));
        assert_eq!(DownloadQuality::Hd720.max_height(), Some(720));

        assert_eq!(DownloadQuality::Sd480.max_bitrate_bps(), Some(3_000_000));
        assert_eq!(DownloadQuality::Sd480.max_height(), Some(480));
    }
}
