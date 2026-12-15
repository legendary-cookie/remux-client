//! Pure playback-engine selection model across platforms, codecs, HDR/DV profiles, and
//! subtitle formats.

#![allow(dead_code)]

use crate::capabilities::{self, Capabilities};
use crate::media::{MediaSource, MediaStream, MediaStreamType};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EngineKind {
    ExoPlayer,
    Mpv,
    WebShaka,
    AvPlayer,
}

impl EngineKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::ExoPlayer => "ExoPlayer",
            Self::Mpv => "mpv",
            Self::WebShaka => "Shaka",
            Self::AvPlayer => "AVPlayer",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlatformTarget {
    AndroidPhone,
    AndroidTv,
    Ios,
    Windows,
    Macos,
    Linux,
    Web,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceCapabilityProfile {
    pub platform: PlatformTarget,
    pub supports_dv: bool,
    pub supports_dv_p7_fel_drop: bool,
    pub supports_hdr10: bool,
    pub supports_passthrough: bool,
    pub prefer_mpv: bool,
}

impl DeviceCapabilityProfile {
    /// Builds a capability profile for the current compilation target from `capabilities` and
    /// probed display HDR information.
    pub fn for_current_platform(capabilities: &Capabilities) -> Self {
        let platform = if cfg!(target_arch = "wasm32") {
            PlatformTarget::Web
        } else if cfg!(target_os = "android") {
            if crate::ui::tokens::is_tv() {
                PlatformTarget::AndroidTv
            } else {
                PlatformTarget::AndroidPhone
            }
        } else if cfg!(target_os = "ios") {
            PlatformTarget::Ios
        } else if cfg!(target_os = "macos") {
            PlatformTarget::Macos
        } else if cfg!(target_os = "linux") {
            PlatformTarget::Linux
        } else {
            PlatformTarget::Windows
        };
        let hdr = capabilities::display_hdr();
        #[cfg(target_os = "android")]
        let supports_passthrough = !nsh_core::prelude::untracked(crate::settings::settings).passthrough_off;
        #[cfg(not(target_os = "android"))]
        let supports_passthrough = capabilities.native && (capabilities.supports_ac3 || capabilities.supports_eac3);

        Self {
            platform,
            supports_dv: hdr.dolby_vision && hdr.dolby_vision_decoder,
            supports_dv_p7_fel_drop: cfg!(target_os = "android") && hdr.dolby_vision,
            supports_hdr10: capabilities.supports_hdr || hdr.hdr10,
            supports_passthrough,
            prefer_mpv: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EngineDecision {
    pub engine: EngineKind,
    pub prefer_direct_play: bool,
    pub drop_dv_fel: bool,
    pub reason: &'static str,
}

fn primary_video(source: &MediaSource) -> Option<&MediaStream> {
    source
        .media_streams
        .iter()
        .find(|s| s.type_ == MediaStreamType::Video && s.is_default)
        .or_else(|| source.media_streams.iter().find(|s| s.type_ == MediaStreamType::Video))
}

fn has_ass_or_ssa(source: &MediaSource) -> bool {
    source.media_streams.iter().any(|s| {
        s.type_ == MediaStreamType::Subtitle
            && s.codec
                .as_deref()
                .is_some_and(|c| matches!(c.to_ascii_lowercase().as_str(), "ass" | "ssa"))
    })
}

fn has_vobsub(source: &MediaSource) -> bool {
    source.media_streams.iter().any(|s| {
        s.type_ == MediaStreamType::Subtitle
            && s.codec.as_deref().is_some_and(|c| {
                matches!(c.to_ascii_lowercase().as_str(), "vobsub" | "dvdsub" | "dvd_subtitle")
            })
    })
}

fn is_lossless_passthrough_audio(source: &MediaSource) -> bool {
    source
        .media_streams
        .iter()
        .find(|s| s.type_ == MediaStreamType::Audio && s.is_default)
        .or_else(|| source.media_streams.iter().find(|s| s.type_ == MediaStreamType::Audio))
        .and_then(|s| s.codec.as_deref())
        .is_some_and(|c| {
            matches!(
                c.to_ascii_lowercase().as_str(),
                "truehd" | "dts" | "dts-hd" | "dtshd" | "dts_hd"
            )
        })
}

/// Decides which playback engine, direct-play preference, and DV P7 FEL-drop setting best fit
/// `profile` and `source`.
pub fn select_engine(profile: &DeviceCapabilityProfile, source: &MediaSource) -> EngineDecision {
    let dv_profile = primary_video(source).and_then(|v| v.dv_profile);
    let is_dv_p7 = dv_profile == Some(7);
    let is_dv_p5 = dv_profile == Some(5);
    let ass = has_ass_or_ssa(source);
    let vobsub = has_vobsub(source);

    match profile.platform {
        PlatformTarget::Web => EngineDecision {
            engine: EngineKind::WebShaka,
            prefer_direct_play: source.supports_direct_play && (!is_dv_p5 || profile.supports_dv),
            drop_dv_fel: false,
            reason: "Web uses Shaka/HTML5 playback engine",
        },

        PlatformTarget::Windows | PlatformTarget::Macos | PlatformTarget::Linux => EngineDecision {
            engine: EngineKind::Mpv,
            prefer_direct_play: true,
            drop_dv_fel: is_dv_p7 && profile.supports_dv_p7_fel_drop,
            reason: "Desktop uses libmpv with direct play",
        },

        PlatformTarget::Ios => {
            if profile.prefer_mpv {
                EngineDecision {
                    engine: EngineKind::Mpv,
                    prefer_direct_play: true,
                    drop_dv_fel: false,
                    reason: "iOS opt-in libmpv enabled",
                }
            } else if ass || vobsub || !source.supports_direct_play {
                EngineDecision {
                    engine: EngineKind::Mpv,
                    prefer_direct_play: true,
                    drop_dv_fel: false,
                    reason: "iOS uses libmpv for ASS/VobSub or non-AVPlayer containers",
                }
            } else {
                EngineDecision {
                    engine: EngineKind::AvPlayer,
                    prefer_direct_play: !is_dv_p5 || profile.supports_dv,
                    drop_dv_fel: false,
                    reason: "iOS uses AVPlayer for native direct play",
                }
            }
        }

        PlatformTarget::AndroidPhone | PlatformTarget::AndroidTv => {
            if profile.prefer_mpv {
                return EngineDecision {
                    engine: EngineKind::Mpv,
                    prefer_direct_play: true,
                    drop_dv_fel: false,
                    reason: "Android opt-in libmpv enabled",
                };
            }

            if is_dv_p7 {
                if profile.supports_dv && profile.supports_dv_p7_fel_drop {
                    return EngineDecision {
                        engine: EngineKind::ExoPlayer,
                        prefer_direct_play: true,
                        drop_dv_fel: true,
                        reason: "Android ExoPlayer plays DV P7 with FEL drop",
                    };
                }
                if profile.supports_dv {
                    return EngineDecision {
                        engine: EngineKind::Mpv,
                        prefer_direct_play: true,
                        drop_dv_fel: false,
                        reason: "Android uses libmpv for DV P7 FEL without ExoPlayer FEL drop",
                    };
                }
                if profile.supports_hdr10 {
                    return EngineDecision {
                        engine: EngineKind::ExoPlayer,
                        prefer_direct_play: source.supports_direct_play,
                        drop_dv_fel: false,
                        reason: "Android ExoPlayer falls back to HDR10 base layer for DV P7",
                    };
                }
                return EngineDecision {
                    engine: EngineKind::Mpv,
                    prefer_direct_play: true,
                    drop_dv_fel: false,
                    reason: "Android uses libmpv to tone-map DV P7 on SDR display",
                };
            }

            if ass || vobsub {
                return EngineDecision {
                    engine: EngineKind::Mpv,
                    prefer_direct_play: true,
                    drop_dv_fel: false,
                    reason: "Android uses libmpv for ASS/VobSub subtitles",
                };
            }

            if is_dv_p5 && !profile.supports_dv {
                return EngineDecision {
                    engine: EngineKind::ExoPlayer,
                    prefer_direct_play: false,
                    drop_dv_fel: false,
                    reason: "DV P5 lacks HDR10 fallback on non-DV Android display",
                };
            }

            let passthrough_blocked = is_lossless_passthrough_audio(source) && !profile.supports_passthrough;
            EngineDecision {
                engine: EngineKind::ExoPlayer,
                prefer_direct_play: source.supports_direct_play && !passthrough_blocked,
                drop_dv_fel: false,
                reason: "Android uses ExoPlayer for standard playback",
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;

    fn stream(index: i64, type_: MediaStreamType, codec: &str) -> MediaStream {
        MediaStream {
            index,
            title: None,
            display_title: None,
            type_,
            bit_rate: None,
            dv_profile: None,
            width: None,
            height: None,
            codec: Some(codec.to_owned()),
            video_range: None,
            video_range_type: None,
            hdr10_plus: false,
            channels: None,
            channel_layout: None,
            audio_spatial_format: None,
            language: None,
            is_default: index == 0,
            is_forced: false,
            is_hearing_impaired: false,
            is_original: false,
        }
    }

    fn source_with(streams: Vec<MediaStream>, supports_direct_play: bool) -> MediaSource {
        MediaSource {
            id: Uuid::new_v4(),
            name: "fixture".to_owned(),
            media_streams: streams,
            size: None,
            bitrate: None,
            container: Some("mkv".to_owned()),
            supports_direct_play,
            transcoding_reasons: Vec::new(),
            probe_unverified: false,
            required_http_headers: Vec::new(),
            provenance: crate::media::StreamProvenance::default(),
            media_attachments: Vec::new(),
        }
    }

    fn android_tv(supports_dv: bool, supports_dv_p7_fel_drop: bool, prefer_mpv: bool) -> DeviceCapabilityProfile {
        DeviceCapabilityProfile {
            platform: PlatformTarget::AndroidTv,
            supports_dv,
            supports_dv_p7_fel_drop,
            supports_hdr10: true,
            supports_passthrough: true,
            prefer_mpv,
        }
    }

    #[test]
    fn android_exoplayer_standard_and_opt_in_mpv() {
        let src = source_with(
            vec![
                stream(0, MediaStreamType::Video, "hevc"),
                stream(1, MediaStreamType::Audio, "eac3"),
                stream(2, MediaStreamType::Subtitle, "srt"),
            ],
            true,
        );

        let default_tv = android_tv(true, true, false);
        let d = select_engine(&default_tv, &src);
        assert_eq!(d.engine, EngineKind::ExoPlayer);
        assert!(d.prefer_direct_play);
        assert!(!d.drop_dv_fel);

        let opt_in = android_tv(true, true, true);
        let d_mpv = select_engine(&opt_in, &src);
        assert_eq!(d_mpv.engine, EngineKind::Mpv);
        assert!(d_mpv.prefer_direct_play);
    }

    #[test]
    fn android_ass_and_vobsub_select_mpv() {
        let profile = DeviceCapabilityProfile {
            platform: PlatformTarget::AndroidPhone,
            supports_dv: false,
            supports_dv_p7_fel_drop: false,
            supports_hdr10: true,
            supports_passthrough: false,
            prefer_mpv: false,
        };

        let ass_src = source_with(
            vec![
                stream(0, MediaStreamType::Video, "hevc"),
                stream(1, MediaStreamType::Subtitle, "ass"),
            ],
            true,
        );
        let d_ass = select_engine(&profile, &ass_src);
        assert_eq!(d_ass.engine, EngineKind::Mpv);
        assert!(d_ass.prefer_direct_play);

        let vob_src = source_with(
            vec![
                stream(0, MediaStreamType::Video, "h264"),
                stream(1, MediaStreamType::Subtitle, "dvdsub"),
            ],
            false,
        );
        let d_vob = select_engine(&profile, &vob_src);
        assert_eq!(d_vob.engine, EngineKind::Mpv);
        assert!(d_vob.prefer_direct_play);
    }

    #[test]
    fn android_dv_p7_fel_drop_vs_mpv_vs_dv_p5() {
        let mut v_p7 = stream(0, MediaStreamType::Video, "hevc");
        v_p7.dv_profile = Some(7);
        let src_p7 = source_with(vec![v_p7], true);

        // Hardware DV + FEL drop -> ExoPlayer with drop_dv_fel = true.
        let with_drop = select_engine(&android_tv(true, true, false), &src_p7);
        assert_eq!(with_drop.engine, EngineKind::ExoPlayer);
        assert!(with_drop.drop_dv_fel);
        assert!(with_drop.prefer_direct_play);

        // Hardware DV without FEL drop -> libmpv to avoid black screen.
        let without_drop = select_engine(&android_tv(true, false, false), &src_p7);
        assert_eq!(without_drop.engine, EngineKind::Mpv);
        assert!(!without_drop.drop_dv_fel);

        // Non-DV HDR10 TV -> ExoPlayer HDR10 base layer fallback.
        let hdr10_only = select_engine(&android_tv(false, false, false), &src_p7);
        assert_eq!(hdr10_only.engine, EngineKind::ExoPlayer);
        assert!(!hdr10_only.drop_dv_fel);
        assert!(hdr10_only.prefer_direct_play);

        // DV P5 on non-DV Android -> cannot direct play without wrong colors.
        let mut v_p5 = stream(0, MediaStreamType::Video, "hevc");
        v_p5.dv_profile = Some(5);
        let src_p5 = source_with(vec![v_p5], true);
        let d_p5 = select_engine(&android_tv(false, false, false), &src_p5);
        assert_eq!(d_p5.engine, EngineKind::ExoPlayer);
        assert!(!d_p5.prefer_direct_play);
    }

    #[test]
    fn desktop_platforms_use_mpv() {
        let src = source_with(vec![stream(0, MediaStreamType::Video, "av1")], true);
        for platform in [PlatformTarget::Windows, PlatformTarget::Macos, PlatformTarget::Linux] {
            let profile = DeviceCapabilityProfile {
                platform,
                supports_dv: false,
                supports_dv_p7_fel_drop: false,
                supports_hdr10: true,
                supports_passthrough: true,
                prefer_mpv: false,
            };
            let d = select_engine(&profile, &src);
            assert_eq!(d.engine, EngineKind::Mpv);
            assert!(d.prefer_direct_play);
        }
    }

    #[test]
    fn ios_avplayer_vs_mpv() {
        let base_ios = DeviceCapabilityProfile {
            platform: PlatformTarget::Ios,
            supports_dv: true,
            supports_dv_p7_fel_drop: false,
            supports_hdr10: true,
            supports_passthrough: false,
            prefer_mpv: false,
        };

        // Direct-playable MP4/HLS -> AVPlayer.
        let direct_src = source_with(
            vec![
                stream(0, MediaStreamType::Video, "hevc"),
                stream(1, MediaStreamType::Audio, "aac"),
            ],
            true,
        );
        let d_av = select_engine(&base_ios, &direct_src);
        assert_eq!(d_av.engine, EngineKind::AvPlayer);
        assert!(d_av.prefer_direct_play);

        // ASS subtitles or non-direct container -> mpv.
        let ass_src = source_with(
            vec![
                stream(0, MediaStreamType::Video, "hevc"),
                stream(1, MediaStreamType::Subtitle, "ass"),
            ],
            true,
        );
        assert_eq!(select_engine(&base_ios, &ass_src).engine, EngineKind::Mpv);

        let mkv_non_direct = source_with(vec![stream(0, MediaStreamType::Video, "hevc")], false);
        assert_eq!(select_engine(&base_ios, &mkv_non_direct).engine, EngineKind::Mpv);

        // Opt-in mpv overrides AVPlayer.
        let mut opt_in = base_ios;
        opt_in.prefer_mpv = true;
        assert_eq!(select_engine(&opt_in, &direct_src).engine, EngineKind::Mpv);
    }

    #[test]
    fn web_uses_shaka() {
        let profile = DeviceCapabilityProfile {
            platform: PlatformTarget::Web,
            supports_dv: false,
            supports_dv_p7_fel_drop: false,
            supports_hdr10: false,
            supports_passthrough: false,
            prefer_mpv: true,
        };

        let direct = source_with(vec![stream(0, MediaStreamType::Video, "h264")], true);
        let d = select_engine(&profile, &direct);
        assert_eq!(d.engine, EngineKind::WebShaka);
        assert!(d.prefer_direct_play);
        assert!(!d.drop_dv_fel);

        // DV P5 on non-DV browser disables direct play preference.
        let mut v_p5 = stream(0, MediaStreamType::Video, "hevc");
        v_p5.dv_profile = Some(5);
        let dv5 = source_with(vec![v_p5], true);
        let d_dv5 = select_engine(&profile, &dv5);
        assert_eq!(d_dv5.engine, EngineKind::WebShaka);
        assert!(!d_dv5.prefer_direct_play);
    }

    #[test]
    fn for_current_platform_maps_capabilities_cleanly() {
        let caps = Capabilities {
            supports_h264: true,
            supports_vp9: true,
            supports_av1: true,
            supports_hevc: true,
            supports_ac3: true,
            supports_eac3: true,
            supports_flac: true,
            supports_aac: true,
            supports_opus: true,
            supports_vorbis: true,
            supports_mp3: true,
            supports_mkv: true,
            supports_hdr: true,
            native: true,
            h264_max: None,
            hevc_max: None,
            user_agent: "Test".to_owned(),
        };
        let profile = DeviceCapabilityProfile::for_current_platform(&caps);
        assert!(profile.supports_hdr10);
        assert!(!profile.prefer_mpv);
        let src = source_with(vec![stream(0, MediaStreamType::Video, "hevc")], true);
        let decision = select_engine(&profile, &src);
        assert!(!decision.engine.label().is_empty());
        assert!(!decision.reason.is_empty());
        if cfg!(any(target_os = "windows", target_os = "macos", target_os = "linux")) {
            assert_eq!(decision.engine, EngineKind::Mpv);
            assert_eq!(decision.engine.label(), "mpv");
        }
    }
}
