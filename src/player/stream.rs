use anyhow::{anyhow, Result};
use uuid::Uuid;

use log::debug;

use super::api::GetMediaSegments;
use super::badges::{audio_summary_label, hdr_label, resolution_label, video_codec_label};
use super::engine::{StreamKind, SubtitleTrack};
use crate::capabilities::Capabilities;
use crate::media::{Media, MediaSource, MediaStreamType as LocalMediaStreamType};
use crate::sdks::{self, MediaSegmentType, MediaStreamType, PlayMethod};
use crate::server::JellyfinServer;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SegmentKind {
    Intro,
    Recap,
    Outro,
    Preview,
    Commercial,
}

impl SegmentKind {
    pub fn skip_label(self) -> &'static str {
        match self {
            SegmentKind::Intro => "Skip intro",
            SegmentKind::Recap => "Skip recap",
            SegmentKind::Outro => "Skip credits",
            SegmentKind::Preview => "Skip preview",
            SegmentKind::Commercial => "Skip ad",
        }
    }
}

/// A stretch of the video the viewer can jump over.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Segment {
    pub kind: SegmentKind,
    pub start_ms: f64,
    pub end_ms: f64,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AudioTrack {
    /// The stream's index in its source.
    pub index: i64,
    pub label: String,
    pub language: Option<String>,
    /// The codec of the stream, as the server names it.
    pub codec: String,
}

/// Everything needed to play one version of an item (kept with a download, `downloads`).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ResolvedStream {
    pub item_id: Uuid,
    pub source_id: Uuid,
    pub url: String,
    pub kind: StreamKind,
    pub method: PlayMethod,
    pub play_session_id: Option<String>,
    pub duration_ms: f64,
    pub audio_tracks: Vec<AudioTrack>,
    pub subtitle_tracks: Vec<SubtitleTrack>,
    pub segments: Vec<Segment>,
    /// The audio track the stream plays, and the subtitle to start with.
    pub audio: Option<i64>,
    pub subtitle: Option<i64>,
    /// The file is played as it is and its picture is Dolby Vision: ExoPlayer plays it on the
    /// device's Dolby Vision decoder, tunneled, where it has one (`ExoView.load`).
    pub dolby_vision: bool,
    /// The container of the version as the server names it: an HLS source (a live channel's
    /// playlist) played as it is is `hls`. Not kept with a download, which is a file.
    #[serde(skip)]
    pub container: Option<sdks::VideoContainer>,
    /// Why the server transcoded this stream, if it did.
    #[serde(default)]
    pub transcoding_reasons: Vec<String>,
    /// Compact video summary (e.g. `"4K · HEVC · DV P8"`).
    #[serde(default)]
    pub video_summary: Option<String>,
    /// Compact audio summary (e.g. `"TrueHD Atmos 7.1"`).
    #[serde(default)]
    pub audio_summary: Option<String>,
    /// Stream bitrate in bits/s, when known.
    #[serde(default)]
    pub bitrate: Option<i64>,
    /// Source file size in bytes, when known.
    #[serde(default)]
    pub size: Option<i64>,
}

impl ResolvedStream {
    /// What the player is given is an HLS playlist: one the server makes, or a source that is one
    /// played as it is.
    pub fn is_playlist(&self) -> bool {
        self.kind == StreamKind::Hls || self.container.as_ref().is_some_and(|c| c.is_hls_input())
    }

    /// As [`Self::is_playlist`], for a browser: a live channel played as it is is taken as a
    /// playlist too, which a `<video>` of Chrome can't play and Shaka can (a stream of MPEG-TS
    /// plays in neither). The container the server names does not say otherwise: where it finds
    /// no stream for the channel it answers with a placeholder `mp4`, while the stream itself,
    /// when asked for, is the channel's playlist.
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    pub fn is_playlist_for_browser(&self, live: bool) -> bool {
        self.is_playlist() || (live && self.kind == StreamKind::Direct && !matches!(self.container, Some(sdks::VideoContainer::Ts)))
    }
}

fn audio_needs_server_stream_with(
    source: Option<&MediaSource>,
    audio: Option<i64>,
    can_pick_audio: impl Fn(&str) -> bool,
) -> bool {
    let Some(wanted) = audio else {
        return false;
    };
    let Some(codec) = source
        .and_then(|s| {
            s.media_streams
                .iter()
                .find(|stream| stream.type_ == LocalMediaStreamType::Audio && stream.index == wanted)
        })
        .and_then(|stream| stream.codec.as_deref())
    else {
        return true;
    };
    !can_pick_audio(codec)
}

/// Whether choosing `audio` requires the server to build a new stream instead of letting the
/// player switch audio tracks in-place on Direct Play.
fn audio_needs_server_stream(source: Option<&MediaSource>, audio: Option<i64>, capabilities: &Capabilities) -> bool {
    audio_needs_server_stream_with(source, audio, |codec| capabilities.player_picks_audio(codec))
}

fn enrich_track_label(mut base: String, is_forced: bool, is_hearing_impaired: bool) -> String {
    let lower = base.to_ascii_lowercase();
    if is_forced && !lower.contains("forced") {
        base.push_str(" [Forced]");
    }
    if is_hearing_impaired
        && !lower.contains("sdh")
        && !lower.contains("hearing impaired")
        && !lower.contains("[cc]")
    {
        base.push_str(" [SDH]");
    }
    base
}

fn summarize_video(source: &MediaSource) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(res) = resolution_label(source) {
        parts.push(res.to_owned());
    }
    if let Some(codec) = video_codec_label(source) {
        parts.push(codec);
    }
    if let Some(hdr) = hdr_label(source) {
        parts.push(hdr);
    }
    if !parts.is_empty() {
        Some(parts.join(" · "))
    } else {
        source.subtitle()
    }
}

fn summarize_audio(source: &MediaSource) -> Option<String> {
    audio_summary_label(source).or_else(|| {
        source
            .media_streams
            .iter()
            .find(|s| s.type_ == LocalMediaStreamType::Audio && s.is_default)
            .or_else(|| source.media_streams.iter().find(|s| s.type_ == LocalMediaStreamType::Audio))
            .and_then(|s| s.display_title.clone())
    })
}

/// The answer of the server about how to play `source` of `item`: the version asked for.
async fn playback_source(
    server: &JellyfinServer,
    item: &Media,
    source: Option<&MediaSource>,
    capabilities: &Capabilities,
    dolby_vision: bool,
    embedded_text: bool,
    audio: Option<i64>,
    burned_subtitle: Option<i64>,
    transcode: bool,
) -> Result<(Option<String>, sdks::MediaSourceInfo)> {
    let force_transcode = transcode || audio_needs_server_stream(source, audio, capabilities);
    let info = server
        .api()
        .execute(sdks::GetPlaybackInfo {
            item_id: item.id,
            request: sdks::PlaybackInfoRequest {
                user_id: Some(server.user_id()),
                device_profile: Some(capabilities.device_profile(dolby_vision, embedded_text)),
                // Jellyfin compares this as text with the id it has, which has no dashes.
                media_source_id: source.map(|s| s.id.simple().to_string()),
                audio_stream_index: audio.map(|a| a as i32),
                // Keep Direct Play enabled when the player can switch the chosen audio track
                // in-place; only force a server stream on unsupported audio codecs or explicit
                // transcode retries.
                enable_direct_play: force_transcode.then_some(false),
                enable_direct_stream: force_transcode.then_some(false),
                // -1 asks for none: otherwise the server picks one by the user's preference, and
                // burns a picture one in, which means a transcode.
                subtitle_stream_index: Some(burned_subtitle.map_or(-1, |s| s as i32)),
                ..Default::default()
            },
        })
        .await?;
    // The version asked for: the server may list others as well, and in another order from one
    // answer to the next, and the track numbers are those of its own file.
    let mut sources = info.media_sources.into_iter().collect::<Vec<_>>();
    let at = source.and_then(|wanted| sources.iter().position(|s| s.id == wanted.id)).unwrap_or(0);
    if at >= sources.len() {
        return Err(anyhow!("The server returned no media sources"));
    }
    Ok((info.play_session_id, sources.swap_remove(at)))
}

/// Chooses the external text subtitle delivery format: raw `"ass"` for ASS/SSA tracks on native
/// desktop `mpv` so `libass` preserves full styling, `"vtt"` everywhere else (Web, Android, Cast).
pub fn subtitle_delivery_format(codec: &str, mpv_native: bool) -> &'static str {
    if mpv_native && matches!(codec.trim().to_ascii_lowercase().as_str(), "ass" | "ssa") {
        "ass"
    } else {
        "vtt"
    }
}

/// Asks the server how to play `item` on this device, and what the version has in it. An
/// `audio` index asks for that track, which can mean a transcode.
pub async fn resolve(
    server: &JellyfinServer,
    item: &Media,
    source: Option<&MediaSource>,
    capabilities: &Capabilities,
    audio: Option<i64>,
    // A picture subtitle to burn into the video.
    burned_subtitle: Option<i64>,
    // A stream the server makes, never the file as it is.
    transcode: bool,
) -> Result<ResolvedStream> {
    debug!(
        "playback info for {} ({:?}): source {:?}, audio {audio:?}, burned subtitle {burned_subtitle:?}",
        item.id,
        item.media_type,
        source.map(|s| s.id),
    );
    let dolby_vision = source.is_some_and(|s| s.dolby_vision_with_fallback());
    // The player reads the text subtitles of a file it plays as it is from the file itself: the
    // server is told so by the profile. A stream the server makes has no such subtitles in it,
    // so then it is asked again, for WebVTT.
    let (mut play_session_id, mut media_source) = playback_source(server, item, source, capabilities, dolby_vision, true, audio, burned_subtitle, transcode).await?;
    if media_source.transcoding_url.is_some() {
        (play_session_id, media_source) =
            playback_source(server, item, source, capabilities, dolby_vision, false, audio, burned_subtitle, transcode).await?;
    }

    debug!(
        "answer: direct play {}, direct stream {}, transcoding url {}, reasons {:?}; asked for subtitle {:?}: {:?}",
        media_source.supports_direct_play,
        media_source.supports_direct_stream,
        media_source.transcoding_url.is_some(),
        media_source.transcoding_reasons,
        burned_subtitle,
        media_source
            .media_streams
            .iter()
            .find(|s| Some(s.index) == burned_subtitle)
            .map(|s| (s.codec.clone(), s.is_external, s.delivery_method.clone(), s.delivery_url.is_some())),
    );
    let (url, kind, method) = if let Some(transcoding_url) = &media_source.transcoding_url {
        (server.url_for(transcoding_url)?.to_string(), StreamKind::Hls, PlayMethod::Transcode)
    } else if media_source.supports_direct_play || media_source.supports_direct_stream {
        (
            server.direct_stream_url(item.id, media_source.id).to_string(),
            StreamKind::Direct,
            PlayMethod::DirectPlay,
        )
    } else {
        return Err(anyhow!("The server can neither play nor transcode this version"));
    };

    let audio_tracks: Vec<AudioTrack> = media_source
        .media_streams
        .iter()
        .filter(|s| s.type_ == MediaStreamType::Audio)
        .enumerate()
        .map(|(n, s)| {
            let base = s
                .display_title
                .clone()
                .or_else(|| s.title.clone())
                .or_else(|| s.language.clone())
                .unwrap_or_else(|| format!("Track {}", n + 1));
            AudioTrack {
                index: s.index,
                label: enrich_track_label(base, s.is_forced, s.is_hearing_impaired),
                language: s.language.clone(),
                codec: s.codec.clone().unwrap_or_default(),
            }
        })
        .collect();

    // What the player reads or draws from the file itself needs no stream of the server's: a
    // picture subtitle of a codec it draws, a text one that the server delivers embedded (which it
    // does as the profile says), and only of the file as it is. The rest of the text ones come as
    // WebVTT, and the pictures can only be burned into the video.
    let direct = kind == StreamKind::Direct;
    let mpv_native =
        cfg!(any(target_os = "windows", target_os = "linux", target_os = "macos")) && capabilities.native;
    let in_file = |s: &sdks::MediaStream| {
        let codec = s.codec.as_deref().unwrap_or("");
        if s.is_text_subtitle_stream() {
            s.delivery_method == Some(sdks::SubtitleDeliveryMethod::Embed) && capabilities.player_reads_text(codec)
        } else {
            capabilities.player_draws_picture(codec)
        }
    };
    let subtitle_tracks: Vec<SubtitleTrack> = media_source
        .media_streams
        .iter()
        .filter(|s| s.type_ == MediaStreamType::Subtitle)
        // A picture the player draws from the file is not in a stream the server made of it.
        .filter(|s| s.is_text_subtitle_stream() || !in_file(s) || direct)
        .enumerate()
        .map(|(n, s)| {
            // The method looks at the codec; the field of the same name is never read from the server.
            let text = s.is_text_subtitle_stream();
            let in_the_file = direct && in_file(s);
            let base = s
                .display_title
                .clone()
                .or_else(|| s.title.clone())
                .or_else(|| s.language.clone())
                .unwrap_or_else(|| format!("Track {}", n + 1));
            SubtitleTrack {
                index: s.index,
                label: enrich_track_label(base, s.is_forced, s.is_hearing_impaired),
                language: s.language.clone(),
                url: if text && !in_the_file {
                    let format = subtitle_delivery_format(s.codec.as_deref().unwrap_or(""), mpv_native);
                    server
                        .subtitle_url_for_format(item.id, media_source.id, s.index, format)
                        .to_string()
                } else {
                    String::new()
                },
                burned: !text && !in_file(s),
                codec: s.codec.clone().unwrap_or_default(),
            }
        })
        .collect();

    debug!(
        "{} streams: {} audio, {} subtitles",
        media_source.media_streams.len(),
        audio_tracks.len(),
        subtitle_tracks.len()
    );
    let mut segments = Vec::new();
    // The segments the server knows of the item, which the version doesn't carry.
    // A live channel has no intro or credits.
    let found = if item.is_live() {
        Err(anyhow!("a live channel"))
    } else {
        server.api().execute(GetMediaSegments { item_id: item.id }).await.map_err(Into::into)
    };
    match found {
        Ok(found) => {
            for segment in found.items {
                let kind = match segment.r#type {
                    MediaSegmentType::Intro => SegmentKind::Intro,
                    MediaSegmentType::Outro => SegmentKind::Outro,
                    MediaSegmentType::Recap => SegmentKind::Recap,
                    MediaSegmentType::Preview => SegmentKind::Preview,
                    MediaSegmentType::Commercial => SegmentKind::Commercial,
                    MediaSegmentType::Other => continue,
                };
                segments.push(Segment {
                    kind,
                    start_ms: segment.start_ticks as f64 / 10_000.0,
                    end_ms: segment.end_ticks as f64 / 10_000.0,
                });
            }
        }
        Err(err) => debug!("no segments: {err}"),
    }
    if let Some(found) = &media_source.segments {
        let kinds = [
            (SegmentKind::Recap, &found.recap),
            (SegmentKind::Intro, &found.intro),
            (SegmentKind::Preview, &found.preview),
            (SegmentKind::Outro, &found.outro),
            (SegmentKind::Commercial, &found.commercial),
        ];
        for (kind, segment) in kinds {
            if let Some(segment) = segment {
                if segments.iter().any(|s| s.kind == kind) {
                    continue;
                }
                segments.push(Segment {
                    kind,
                    start_ms: segment.start_ticks as f64 / 10_000.0,
                    end_ms: segment.end_ticks as f64 / 10_000.0,
                });
            }
        }
    }

    // The one asked for, which is burned in, else the version's default if the player can show it.
    let subtitle = burned_subtitle
        .filter(|index| subtitle_tracks.iter().any(|t| t.index == *index && t.burned))
        .or(media_source
            .default_subtitle_stream_index
            .filter(|index| subtitle_tracks.iter().any(|t| t.index == *index && !t.burned)));

    debug!(
        "resolved: source {}, {method:?} as {kind:?}, subtitle {subtitle:?} ({} tracks, {} burned), audio {:?}",
        media_source.id,
        subtitle_tracks.len(),
        subtitle_tracks.iter().filter(|t| t.burned).count(),
        audio.or(media_source.default_audio_stream_index),
    );
    let dolby_vision = matches!(method, PlayMethod::DirectPlay)
        && media_source.media_streams.iter().any(|s| s.type_ == MediaStreamType::Video && s.dv_profile.is_some());
    let container = media_source.container.clone();
    let duration_ms = media_source.run_time_ticks.unwrap_or(0) as f64 / 10_000.0;
    let resolved_audio = audio.or(media_source.default_audio_stream_index);
    let source_meta = MediaSource::from(media_source);
    let video_summary = summarize_video(&source_meta);
    let audio_summary = summarize_audio(&source_meta);
    Ok(ResolvedStream {
        item_id: item.id,
        source_id: source_meta.id,
        url,
        kind,
        method,
        play_session_id,
        duration_ms,
        audio: resolved_audio,
        subtitle,
        audio_tracks,
        subtitle_tracks,
        segments,
        dolby_vision,
        container,
        transcoding_reasons: source_meta.transcoding_reasons,
        video_summary,
        audio_summary,
        bitrate: source_meta.bitrate,
        size: source_meta.size,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::MediaStream;

    fn stream(kind: StreamKind, container: Option<sdks::VideoContainer>) -> ResolvedStream {
        ResolvedStream {
            item_id: Uuid::nil(),
            source_id: Uuid::nil(),
            url: String::new(),
            kind,
            method: PlayMethod::DirectPlay,
            play_session_id: None,
            duration_ms: 0.0,
            audio_tracks: vec![],
            subtitle_tracks: vec![],
            segments: vec![],
            audio: None,
            subtitle: None,
            dolby_vision: false,
            container,
            transcoding_reasons: vec![],
            video_summary: None,
            audio_summary: None,
            bitrate: None,
            size: None,
        }
    }

    fn test_source_with_audio(index: i64, codec: &str) -> MediaSource {
        MediaSource {
            id: Uuid::new_v4(),
            name: "test".to_owned(),
            media_streams: vec![MediaStream {
                index,
                title: None,
                display_title: None,
                type_: LocalMediaStreamType::Audio,
                bit_rate: None,
                dv_profile: None,
                width: None,
                height: None,
                codec: Some(codec.to_owned()),
                video_range: None,
                video_range_type: None,
                hdr10_plus: false,
                channels: Some(6),
                channel_layout: Some("5.1".to_owned()),
                audio_spatial_format: None,
                language: Some("eng".to_owned()),
                is_default: true,
                is_forced: false,
                is_hearing_impaired: false,
                is_original: false,
            }],
            size: None,
            bitrate: None,
            container: Some("mkv".to_owned()),
            supports_direct_play: true,
            transcoding_reasons: vec![],
            probe_unverified: false,
            required_http_headers: vec![],
            provenance: crate::media::StreamProvenance::default(),
            media_attachments: vec![],
        }
    }

    fn browser_caps() -> Capabilities {
        Capabilities {
            supports_h264: true,
            supports_vp9: true,
            supports_av1: false,
            supports_hevc: false,
            supports_ac3: false,
            supports_eac3: false,
            supports_flac: true,
            supports_aac: true,
            supports_opus: true,
            supports_vorbis: true,
            supports_mp3: true,
            supports_mkv: false,
            supports_hdr: false,
            native: false,
            h264_max: None,
            hevc_max: None,
            user_agent: "TestBrowser".to_owned(),
        }
    }

    #[test]
    fn a_live_channel_is_a_playlist_to_a_browser_whatever_container_it_is_named_but_ts() {
        use sdks::VideoContainer::*;
        // A channel the server names mp4 (its placeholder) whose address is a playlist.
        assert!(stream(StreamKind::Direct, Some(Mp4)).is_playlist_for_browser(true));
        assert!(stream(StreamKind::Direct, Some(Mkv)).is_playlist_for_browser(true));
        assert!(stream(StreamKind::Direct, None).is_playlist_for_browser(true));
        // MPEG-TS plays in neither, so it is not handed to Shaka.
        assert!(!stream(StreamKind::Direct, Some(Ts)).is_playlist_for_browser(true));
        // A film is what its container says.
        assert!(!stream(StreamKind::Direct, Some(Mp4)).is_playlist_for_browser(false));
        // A stream the server makes is a playlist anyway.
        assert!(stream(StreamKind::Hls, Some(Mp4)).is_playlist_for_browser(false));
    }

    #[test]
    fn audio_needs_server_stream_preserves_direct_play_for_in_place_codecs() {
        let src_aac = test_source_with_audio(2, "aac");
        let src_truehd = test_source_with_audio(2, "truehd");

        // No explicit audio override never forces server stream.
        assert!(!audio_needs_server_stream_with(Some(&src_aac), None, |_| false));

        // Player that picks AAC in-place keeps direct play enabled.
        assert!(!audio_needs_server_stream_with(Some(&src_aac), Some(2), |c| c == "aac"));

        // Unsupported codec or missing audio index forces server stream.
        assert!(audio_needs_server_stream_with(Some(&src_truehd), Some(2), |c| c == "aac"));
        assert!(audio_needs_server_stream_with(Some(&src_aac), Some(99), |_| true));
        assert!(audio_needs_server_stream_with(None, Some(2), |_| true));

        // Non-native browser capabilities always force server stream on explicit audio switch.
        let browser = browser_caps();
        assert!(audio_needs_server_stream(Some(&src_aac), Some(2), &browser));
        assert!(!audio_needs_server_stream(Some(&src_aac), None, &browser));
    }

    #[test]
    fn resolved_stream_deserializes_legacy_json_without_telemetry_fields() {
        let legacy = serde_json::json!({
            "item_id": Uuid::nil(),
            "source_id": Uuid::nil(),
            "url": "file:///tmp/video.mkv",
            "kind": "Direct",
            "method": "DirectPlay",
            "play_session_id": null,
            "duration_ms": 120000.0,
            "audio_tracks": [],
            "subtitle_tracks": [],
            "segments": [],
            "audio": 1,
            "subtitle": null,
            "dolby_vision": false
        });
        let parsed: ResolvedStream = serde_json::from_value(legacy).unwrap();
        assert!(parsed.transcoding_reasons.is_empty());
        assert_eq!(parsed.video_summary, None);
        assert_eq!(parsed.audio_summary, None);
        assert_eq!(parsed.bitrate, None);
        assert_eq!(parsed.size, None);
    }

    #[test]
    fn enrich_track_label_appends_forced_and_sdh_without_duplication() {
        assert_eq!(enrich_track_label("English".to_owned(), true, false), "English [Forced]");
        assert_eq!(enrich_track_label("English".to_owned(), false, true), "English [SDH]");
        assert_eq!(enrich_track_label("English (Forced)".to_owned(), true, false), "English (Forced)");
        assert_eq!(enrich_track_label("English SDH".to_owned(), false, true), "English SDH");
    }

    #[test]
    fn subtitle_delivery_format_preserves_ass_ssa_for_mpv_only() {
        assert_eq!(subtitle_delivery_format("ass", true), "ass");
        assert_eq!(subtitle_delivery_format("ASS", true), "ass");
        assert_eq!(subtitle_delivery_format("ssa", true), "ass");
        assert_eq!(subtitle_delivery_format(" SSA ", true), "ass");
        assert_eq!(subtitle_delivery_format("srt", true), "vtt");
        assert_eq!(subtitle_delivery_format("subrip", true), "vtt");
        assert_eq!(subtitle_delivery_format("vtt", true), "vtt");
        assert_eq!(subtitle_delivery_format("", true), "vtt");

        // Non-mpv platforms (Web, Android ExoPlayer, Chromecast) always receive WebVTT.
        assert_eq!(subtitle_delivery_format("ass", false), "vtt");
        assert_eq!(subtitle_delivery_format("ssa", false), "vtt");
        assert_eq!(subtitle_delivery_format("srt", false), "vtt");
    }
}
