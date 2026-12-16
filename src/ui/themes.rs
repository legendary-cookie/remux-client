//! Runtime theming, accent colors, typography, and corner radius engine for Remux Plus.
//!
//! Builds a shadcn/tweakcn-compatible `cssVars` JSON payload and applies it live via
//! `nsh_base::theme::tokens_of` + `nsh_core::element::set_tokens` (and `set_appearance` for
//! light/dark switching) without requiring an app restart.

use nsh_core::element::set_tokens;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::settings::Settings;

/// Curated, cinema-grade color themes (inspired by Moonfin & Jellyfin community themes).
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemePreset {
    /// Remux Plus signature: matte deep cinema emerald + brushed warm gold.
    #[default]
    CinemaEmerald,
    /// True `#000000` OLED black for zero-glow living-room viewing.
    ObsidianOled,
    /// Warm dark studio charcoal with amber highlights.
    WarmStudio,
    /// Deep midnight blue-slate with crisp ice accents.
    ArcticSlate,
    /// Nordic Polar Night (`#242933`) with Frost blue accents.
    NordFrost,
    /// Clean high-contrast warm paper light mode.
    Daylight,
    /// Original Remux neutral monochrome dark theme.
    ClassicRemux,
}

impl ThemePreset {
    pub const ALL: [Self; 7] = [
        Self::CinemaEmerald,
        Self::ObsidianOled,
        Self::WarmStudio,
        Self::ArcticSlate,
        Self::NordFrost,
        Self::Daylight,
        Self::ClassicRemux,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::CinemaEmerald => "Cinema Emerald",
            Self::ObsidianOled => "Obsidian OLED",
            Self::WarmStudio => "Warm Studio",
            Self::ArcticSlate => "Arctic Slate",
            Self::NordFrost => "Nord Frost",
            Self::Daylight => "Daylight (Light)",
            Self::ClassicRemux => "Classic Monochrome",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::CinemaEmerald => "Deep matte emerald with brushed warm gold accents",
            Self::ObsidianOled => "Pure #000000 black background for OLED displays",
            Self::WarmStudio => "Warm dark charcoal with studio amber highlights",
            Self::ArcticSlate => "Midnight blue-slate with cool sky accents",
            Self::NordFrost => "Nordic Polar Night surfaces with frost accents",
            Self::Daylight => "High-contrast warm paper light theme",
            Self::ClassicRemux => "Original neutral dark monochrome",
        }
    }

    pub fn is_light(self) -> bool {
        matches!(self, Self::Daylight)
    }
}

/// Optional accent color override layered on top of any [`ThemePreset`].
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AccentPreset {
    #[default]
    ThemeDefault,
    WarmGold,
    Emerald,
    Amber,
    Crimson,
    Cobalt,
    Teal,
}

impl AccentPreset {
    pub const ALL: [Self; 7] = [
        Self::ThemeDefault,
        Self::WarmGold,
        Self::Emerald,
        Self::Amber,
        Self::Crimson,
        Self::Cobalt,
        Self::Teal,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::ThemeDefault => "Theme default",
            Self::WarmGold => "Warm Gold",
            Self::Emerald => "Cinema Emerald",
            Self::Amber => "Signal Amber",
            Self::Crimson => "Cinema Crimson",
            Self::Cobalt => "Studio Cobalt",
            Self::Teal => "Ocean Teal",
        }
    }

    /// Returns `(primary, primary_foreground, ring, live)` when overriding the theme default.
    fn colors(self, is_light: bool) -> Option<(&'static str, &'static str, &'static str, &'static str)> {
        match self {
            Self::ThemeDefault => None,
            Self::WarmGold => {
                if is_light {
                    Some(("#9a6b13", "#ffffff", "#b8861e", "#b8861e"))
                } else {
                    Some(("#e5b95c", "#111610", "#e5b95c", "#e5b95c"))
                }
            }
            Self::Emerald => {
                if is_light {
                    Some(("#166534", "#ffffff", "#15803d", "#15803d"))
                } else {
                    Some(("#34d399", "#071a12", "#34d399", "#34d399"))
                }
            }
            Self::Amber => {
                if is_light {
                    Some(("#b45309", "#ffffff", "#d97706", "#d97706"))
                } else {
                    Some(("#f59e0b", "#140d02", "#f59e0b", "#f59e0b"))
                }
            }
            Self::Crimson => Some(("#e11d48", "#ffffff", "#f43f5e", "#f43f5e")),
            Self::Cobalt => Some(("#2563eb", "#ffffff", "#3b82f6", "#3b82f6")),
            Self::Teal => {
                if is_light {
                    Some(("#0f766e", "#ffffff", "#0d9488", "#0d9488"))
                } else {
                    Some(("#2dd4bf", "#04221f", "#2dd4bf", "#2dd4bf"))
                }
            }
        }
    }
}

/// UI typeface stack applied to `--font-sans`.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FontFamily {
    #[default]
    System,
    Geometric,
    Humanist,
    Editorial,
    Monospace,
}

impl FontFamily {
    pub const ALL: [Self; 5] = [
        Self::System,
        Self::Geometric,
        Self::Humanist,
        Self::Editorial,
        Self::Monospace,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::System => "System default",
            Self::Geometric => "Geometric Sans (Inter)",
            Self::Humanist => "Humanist Sans",
            Self::Editorial => "Editorial Serif",
            Self::Monospace => "Technical Mono",
        }
    }

    pub fn css_stack(self) -> Option<&'static str> {
        match self {
            Self::System => None,
            Self::Geometric => Some("Inter, Segoe UI, Helvetica Neue, Arial, sans-serif"),
            Self::Humanist => Some("Segoe UI, Candara, Noto Sans, Ubuntu, sans-serif"),
            Self::Editorial => Some("Georgia, Charter, Cambria, Times New Roman, serif"),
            Self::Monospace => Some("JetBrains Mono, Cascadia Code, Consolas, monospace"),
        }
    }
}

/// Global UI text size multiplier.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FontScale {
    Compact,
    #[default]
    Default,
    Large,
    ExtraLarge,
}

impl FontScale {
    pub const ALL: [Self; 4] = [Self::Compact, Self::Default, Self::Large, Self::ExtraLarge];

    pub fn label(self) -> &'static str {
        match self {
            Self::Compact => "Compact (90%)",
            Self::Default => "Default (100%)",
            Self::Large => "Large (112%)",
            Self::ExtraLarge => "Extra large (125%)",
        }
    }

    pub fn factor(self) -> f32 {
        match self {
            Self::Compact => 0.90,
            Self::Default => 1.00,
            Self::Large => 1.12,
            Self::ExtraLarge => 1.25,
        }
    }
}

/// Corner roundness applied to `--radius`.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CornerStyle {
    Sharp,
    #[default]
    Balanced,
    Rounded,
    Soft,
}

impl CornerStyle {
    pub const ALL: [Self; 4] = [Self::Sharp, Self::Balanced, Self::Rounded, Self::Soft];

    pub fn label(self) -> &'static str {
        match self {
            Self::Sharp => "Sharp (4 px)",
            Self::Balanced => "Balanced (8 px)",
            Self::Rounded => "Rounded (14 px)",
            Self::Soft => "Soft (20 px)",
        }
    }

    pub fn css_rem(self) -> &'static str {
        match self {
            Self::Sharp => "0.25rem",
            Self::Balanced => "0.5rem",
            Self::Rounded => "0.875rem",
            Self::Soft => "1.25rem",
        }
    }
}

/// Poster card density in grids and shelves.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CardDensity {
    Compact,
    #[default]
    Standard,
    Cozy,
}

impl CardDensity {
    pub const ALL: [Self; 3] = [Self::Compact, Self::Standard, Self::Cozy];

    pub fn label(self) -> &'static str {
        match self {
            Self::Compact => "Compact",
            Self::Standard => "Standard",
            Self::Cozy => "Cozy",
        }
    }

    pub fn width_scale(self) -> f32 {
        match self {
            Self::Compact => 0.86,
            Self::Standard => 1.00,
            Self::Cozy => 1.16,
        }
    }
}

fn palette_vars(preset: ThemePreset) -> Map<String, Value> {
    let mut m = Map::new();
    let mut set = |k: &str, v: &str| {
        m.insert(k.to_owned(), Value::String(v.to_owned()));
    };

    match preset {
        ThemePreset::CinemaEmerald => {
            set("background", "#101912");
            set("foreground", "#f5f5f0");
            set("card", "#1a271d");
            set("card-foreground", "#f5f5f0");
            set("popover", "#141f16");
            set("popover-foreground", "#f5f5f0");
            set("primary", "#e5b95c");
            set("primary-foreground", "#101912");
            set("secondary", "#1f2e22");
            set("secondary-foreground", "#f5f5f0");
            set("muted", "#1b281e");
            set("muted-foreground", "rgba(245, 245, 240, 0.60)");
            set("accent", "rgba(229, 185, 92, 0.14)");
            set("accent-foreground", "#f5f5f0");
            set("destructive", "#f87171");
            set("border", "rgba(229, 185, 92, 0.14)");
            set("input", "rgba(245, 245, 240, 0.16)");
            set("ring", "#e5b95c");
            set("glass", "rgba(16, 25, 18, 0.68)");
            set("glass-solid", "rgba(20, 31, 22, 0.95)");
            set("glass-highlight", "rgba(229, 185, 92, 0.10)");
            set("scrim", "rgba(0, 0, 0, 0.62)");
            set("subtitle-edge", "#000000");
            set("subtitle-preview", "#4d5d51");
            set("shade", "rgba(0, 0, 0, 0.50)");
            set("secondary-text", "rgba(245, 245, 240, 0.72)");
            set("rating-star", "#e5b95c");
            set("skeleton", "#1d2b20");
            set("avatar", "#254029");
            set("track", "rgba(245, 245, 240, 0.25)");
            set("sheet", "#162219");
            set("group", "#1f2e22");
            set("positive", "#4ade80");
            set("favorites-tint", "rgba(225, 29, 72, 0.45)");
            set("playlists-tint", "rgba(180, 130, 32, 0.48)");
            set("downloads-tint", "rgba(13, 148, 136, 0.48)");
            set("live", "#e5b95c");
        }
        ThemePreset::ObsidianOled => {
            set("background", "#000000");
            set("foreground", "#ffffff");
            set("card", "#121214");
            set("card-foreground", "#ffffff");
            set("popover", "#0c0c0e");
            set("popover-foreground", "#ffffff");
            set("primary", "#ffffff");
            set("primary-foreground", "#000000");
            set("secondary", "#18181b");
            set("secondary-foreground", "#ffffff");
            set("muted", "#18181b");
            set("muted-foreground", "rgba(255, 255, 255, 0.58)");
            set("accent", "rgba(255, 255, 255, 0.10)");
            set("accent-foreground", "#ffffff");
            set("destructive", "#f87171");
            set("border", "rgba(255, 255, 255, 0.12)");
            set("input", "rgba(255, 255, 255, 0.16)");
            set("ring", "rgba(255, 255, 255, 0.95)");
            set("glass", "rgba(0, 0, 0, 0.76)");
            set("glass-solid", "rgba(12, 12, 14, 0.96)");
            set("glass-highlight", "rgba(255, 255, 255, 0.08)");
            set("scrim", "rgba(0, 0, 0, 0.70)");
            set("subtitle-edge", "#000000");
            set("subtitle-preview", "#475569");
            set("shade", "rgba(0, 0, 0, 0.55)");
            set("secondary-text", "rgba(255, 255, 255, 0.72)");
            set("rating-star", "#fbbf24");
            set("skeleton", "#18181b");
            set("avatar", "#27272a");
            set("track", "rgba(255, 255, 255, 0.25)");
            set("sheet", "#0e0e10");
            set("group", "#18181b");
            set("positive", "#4ade80");
            set("favorites-tint", "rgba(225, 29, 72, 0.45)");
            set("playlists-tint", "rgba(59, 130, 246, 0.45)");
            set("downloads-tint", "rgba(13, 148, 136, 0.45)");
            set("live", "#f59e0b");
        }
        ThemePreset::WarmStudio => {
            set("background", "#181412");
            set("foreground", "#faf6f0");
            set("card", "#26201c");
            set("card-foreground", "#faf6f0");
            set("popover", "#1f1916");
            set("popover-foreground", "#faf6f0");
            set("primary", "#f59e0b");
            set("primary-foreground", "#181412");
            set("secondary", "#2d2520");
            set("secondary-foreground", "#faf6f0");
            set("muted", "#26201c");
            set("muted-foreground", "rgba(250, 246, 240, 0.58)");
            set("accent", "rgba(245, 158, 11, 0.14)");
            set("accent-foreground", "#faf6f0");
            set("destructive", "#f87171");
            set("border", "rgba(250, 246, 240, 0.12)");
            set("input", "rgba(250, 246, 240, 0.16)");
            set("ring", "#f59e0b");
            set("glass", "rgba(24, 20, 18, 0.68)");
            set("glass-solid", "rgba(31, 25, 22, 0.95)");
            set("glass-highlight", "rgba(245, 158, 11, 0.08)");
            set("scrim", "rgba(0, 0, 0, 0.62)");
            set("subtitle-edge", "#000000");
            set("subtitle-preview", "#5c534a");
            set("shade", "rgba(0, 0, 0, 0.50)");
            set("secondary-text", "rgba(250, 246, 240, 0.72)");
            set("rating-star", "#fbbf24");
            set("skeleton", "#2b241f");
            set("avatar", "#78350f");
            set("track", "rgba(250, 246, 240, 0.25)");
            set("sheet", "#211b18");
            set("group", "#2d2520");
            set("positive", "#5a9a68");
            set("favorites-tint", "rgba(225, 29, 72, 0.48)");
            set("playlists-tint", "rgba(217, 119, 6, 0.48)");
            set("downloads-tint", "rgba(13, 148, 136, 0.48)");
            set("live", "#f59e0b");
        }
        ThemePreset::ArcticSlate => {
            set("background", "#0f172a");
            set("foreground", "#f8fafc");
            set("card", "#1e293b");
            set("card-foreground", "#f8fafc");
            set("popover", "#152033");
            set("popover-foreground", "#f8fafc");
            set("primary", "#38bdf8");
            set("primary-foreground", "#0b1220");
            set("secondary", "#1e293b");
            set("secondary-foreground", "#f8fafc");
            set("muted", "#1e293b");
            set("muted-foreground", "rgba(248, 250, 252, 0.60)");
            set("accent", "rgba(56, 189, 248, 0.14)");
            set("accent-foreground", "#f8fafc");
            set("destructive", "#f87171");
            set("border", "rgba(148, 163, 184, 0.18)");
            set("input", "rgba(148, 163, 184, 0.22)");
            set("ring", "#38bdf8");
            set("glass", "rgba(15, 23, 42, 0.68)");
            set("glass-solid", "rgba(21, 32, 51, 0.95)");
            set("glass-highlight", "rgba(56, 189, 248, 0.08)");
            set("scrim", "rgba(0, 0, 0, 0.60)");
            set("subtitle-edge", "#000000");
            set("subtitle-preview", "#475569");
            set("shade", "rgba(0, 0, 0, 0.48)");
            set("secondary-text", "rgba(248, 250, 252, 0.72)");
            set("rating-star", "#fbbf24");
            set("skeleton", "#1e293b");
            set("avatar", "#1d4ed8");
            set("track", "rgba(248, 250, 252, 0.25)");
            set("sheet", "#162033");
            set("group", "#1e293b");
            set("positive", "#34d399");
            set("favorites-tint", "rgba(225, 29, 72, 0.48)");
            set("playlists-tint", "rgba(37, 99, 235, 0.48)");
            set("downloads-tint", "rgba(13, 148, 136, 0.48)");
            set("live", "#38bdf8");
        }
        ThemePreset::NordFrost => {
            set("background", "#242933");
            set("foreground", "#eceff4");
            set("card", "#2e3440");
            set("card-foreground", "#eceff4");
            set("popover", "#272c36");
            set("popover-foreground", "#eceff4");
            set("primary", "#88c0d0");
            set("primary-foreground", "#1d222b");
            set("secondary", "#3b4252");
            set("secondary-foreground", "#eceff4");
            set("muted", "#2e3440");
            set("muted-foreground", "rgba(236, 239, 244, 0.62)");
            set("accent", "rgba(136, 192, 208, 0.16)");
            set("accent-foreground", "#eceff4");
            set("destructive", "#bf616a");
            set("border", "rgba(216, 222, 233, 0.14)");
            set("input", "rgba(216, 222, 233, 0.18)");
            set("ring", "#88c0d0");
            set("glass", "rgba(36, 41, 51, 0.70)");
            set("glass-solid", "rgba(46, 52, 64, 0.95)");
            set("glass-highlight", "rgba(136, 192, 208, 0.10)");
            set("scrim", "rgba(0, 0, 0, 0.58)");
            set("subtitle-edge", "#000000");
            set("subtitle-preview", "#4c566a");
            set("shade", "rgba(0, 0, 0, 0.45)");
            set("secondary-text", "rgba(236, 239, 244, 0.74)");
            set("rating-star", "#ebcb8b");
            set("skeleton", "#3b4252");
            set("avatar", "#5e81ac");
            set("track", "rgba(236, 239, 244, 0.25)");
            set("sheet", "#2b303b");
            set("group", "#3b4252");
            set("positive", "#a3be8c");
            set("favorites-tint", "rgba(191, 97, 106, 0.52)");
            set("playlists-tint", "rgba(94, 129, 172, 0.52)");
            set("downloads-tint", "rgba(143, 188, 187, 0.48)");
            set("live", "#88c0d0");
        }
        ThemePreset::Daylight => {
            set("background", "#f6f5f0");
            set("foreground", "#141815");
            set("card", "#ffffff");
            set("card-foreground", "#141815");
            set("popover", "#ffffff");
            set("popover-foreground", "#141815");
            set("primary", "#1b3a24");
            set("primary-foreground", "#ffffff");
            set("secondary", "#ebe9e1");
            set("secondary-foreground", "#141815");
            set("muted", "#ebe9e1");
            set("muted-foreground", "rgba(20, 24, 21, 0.62)");
            set("accent", "rgba(27, 58, 36, 0.10)");
            set("accent-foreground", "#141815");
            set("destructive", "#dc2626");
            set("border", "rgba(20, 24, 21, 0.12)");
            set("input", "rgba(20, 24, 21, 0.18)");
            set("ring", "#1b3a24");
            set("glass", "rgba(246, 245, 240, 0.78)");
            set("glass-solid", "rgba(255, 255, 255, 0.96)");
            set("glass-highlight", "rgba(255, 255, 255, 0.60)");
            set("scrim", "rgba(0, 0, 0, 0.55)");
            set("subtitle-edge", "#000000");
            set("subtitle-preview", "#5d6b78");
            set("shade", "rgba(0, 0, 0, 0.45)");
            set("secondary-text", "rgba(20, 24, 21, 0.72)");
            set("rating-star", "#d97706");
            set("skeleton", "#e4e2d9");
            set("avatar", "#254029");
            set("track", "rgba(20, 24, 21, 0.22)");
            set("sheet", "#ffffff");
            set("group", "#f0efe9");
            set("positive", "#15803d");
            set("favorites-tint", "rgba(225, 29, 72, 0.32)");
            set("playlists-tint", "rgba(180, 130, 32, 0.35)");
            set("downloads-tint", "rgba(13, 148, 136, 0.32)");
            set("live", "#1b3a24");
        }
        ThemePreset::ClassicRemux => {
            set("background", "#171717");
            set("foreground", "#ffffff");
            set("card", "#262626");
            set("card-foreground", "#ffffff");
            set("popover", "#18181c");
            set("popover-foreground", "#ffffff");
            set("primary", "#ffffff");
            set("primary-foreground", "#0a0a0a");
            set("secondary", "#262626");
            set("secondary-foreground", "#ffffff");
            set("muted", "#262626");
            set("muted-foreground", "rgba(255, 255, 255, 0.55)");
            set("accent", "rgba(255, 255, 255, 0.10)");
            set("accent-foreground", "#ffffff");
            set("destructive", "#f87171");
            set("border", "rgba(255, 255, 255, 0.10)");
            set("input", "rgba(255, 255, 255, 0.15)");
            set("ring", "rgba(255, 255, 255, 0.95)");
            set("glass", "rgba(14, 14, 18, 0.55)");
            set("glass-solid", "rgba(24, 24, 28, 0.94)");
            set("glass-highlight", "rgba(255, 255, 255, 0.06)");
            set("scrim", "rgba(0, 0, 0, 0.60)");
            set("subtitle-edge", "#000000");
            set("subtitle-preview", "#5d6b78");
            set("shade", "rgba(0, 0, 0, 0.45)");
            set("secondary-text", "rgba(255, 255, 255, 0.70)");
            set("rating-star", "#fbbf24");
            set("skeleton", "#242428");
            set("avatar", "#312e81");
            set("track", "rgba(255, 255, 255, 0.25)");
            set("sheet", "#1c1c1e");
            set("group", "#2c2c2e");
            set("positive", "#5a9a68");
            set("favorites-tint", "rgba(225, 29, 72, 0.5)");
            set("playlists-tint", "rgba(124, 58, 237, 0.5)");
            set("downloads-tint", "rgba(13, 148, 136, 0.5)");
            set("live", "#a855f7");
        }
    }

    m
}

/// Builds the complete `cssVars` theme JSON for `settings`.
pub fn build_theme_json(settings: &Settings) -> String {
    let mut vars = palette_vars(settings.theme_preset);
    vars.insert(
        "radius".to_owned(),
        Value::String(settings.corner_style.css_rem().to_owned()),
    );
    if let Some((primary, primary_fg, ring, live)) =
        settings.accent_preset.colors(settings.theme_preset.is_light())
    {
        vars.insert("primary".to_owned(), Value::String(primary.to_owned()));
        vars.insert(
            "primary-foreground".to_owned(),
            Value::String(primary_fg.to_owned()),
        );
        vars.insert("ring".to_owned(), Value::String(ring.to_owned()));
        vars.insert("live".to_owned(), Value::String(live.to_owned()));
    }
    if let Some(stack) = settings.font_family.css_stack() {
        vars.insert("font-sans".to_owned(), Value::String(stack.to_owned()));
    }

    serde_json::json!({
        "cssVars": {
            "theme": Value::Object(vars),
        }
    })
    .to_string()
}

/// Applies the user's current theme, accent, font family, and corner radius live to NSH.
pub fn apply(settings: &Settings) {
    let json = build_theme_json(settings);
    match nsh_base::tokens_of(Some(&json)) {
        Ok(tokens) => {
            set_tokens(tokens);
        }
        Err(err) => {
            log::warn!("remux-plus theme apply failed: {err}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_theme_accent_font_and_corner_parses_cleanly() {
        for preset in ThemePreset::ALL {
            for accent in AccentPreset::ALL {
                let mut s = Settings::default();
                s.theme_preset = preset;
                s.accent_preset = accent;
                s.font_family = FontFamily::Geometric;
                s.corner_style = CornerStyle::Rounded;
                let json = build_theme_json(&s);
                let tokens = nsh_base::tokens_of(Some(&json))
                    .unwrap_or_else(|e| panic!("theme {preset:?} + {accent:?} failed: {e}"));
                assert!(tokens.color("background").is_some());
                assert!(tokens.color("primary").is_some());
                assert!(tokens.color("glass").is_some());
                assert!(tokens.number("radius").is_some());
            }
        }
    }

    #[test]
    fn font_scales_and_card_densities_are_strictly_ordered() {
        assert!(FontScale::Compact.factor() < FontScale::Default.factor());
        assert!(FontScale::Default.factor() < FontScale::Large.factor());
        assert!(FontScale::Large.factor() < FontScale::ExtraLarge.factor());
        assert!(CardDensity::Compact.width_scale() < CardDensity::Standard.width_scale());
        assert!(CardDensity::Standard.width_scale() < CardDensity::Cozy.width_scale());
    }
}
