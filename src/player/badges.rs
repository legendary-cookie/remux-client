//! Structured quality/capability badges and filter predicates for a title's versions
//! (`MediaSource`), shared by the version picker sheet and binge-matching.

use crate::media::{MediaSource, MediaStream, MediaStreamType, SourceKind};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BadgeTone {
    Neutral,
    Accent,
    Highlight,
    Warn,
    Muted,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Badge {
    pub label: String,
    pub tone: BadgeTone,
}

impl Badge {
    fn new(label: impl Into<String>, tone: BadgeTone) -> Self {
        Self { label: label.into(), tone }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SourceFilter {
    FourK,
    Hd1080,
    Hdr,
    DirectPlay,
    Cached,
    Local,
}

impl SourceFilter {
    pub const ALL: [Self; 6] = [
        Self::FourK,
        Self::Hd1080,
        Self::Hdr,
        Self::DirectPlay,
        Self::Cached,
        Self::Local,
    ];

    pub fn label(&self) -> &'static str {
        match self {
            Self::FourK => "4K",
            Self::Hd1080 => "1080p",
            Self::Hdr => "HDR",
            Self::DirectPlay => "Direct Play",
            Self::Cached => "Cached",
            Self::Local => "Local",
        }
    }

    fn matches(&self, source: &MediaSource) -> bool {
        match self {
            Self::FourK => resolution_label(source) == Some("4K"),
            Self::Hd1080 => resolution_label(source) == Some("1080p"),
            Self::Hdr => hdr_label(source).is_some(),
            Self::DirectPlay => source.supports_direct_play,
            Self::Cached => source.provenance.cached == Some(true),
            Self::Local => source.provenance.kind == Some(SourceKind::Local),
        }
    }
}

/// Filters that strictly partition `sources` (match at least one source, and not all of them).
pub fn available_filters(sources: &[MediaSource]) -> Vec<SourceFilter> {
    let total = sources.len();
    if total < 2 {
        return Vec::new();
    }
    SourceFilter::ALL
        .into_iter()
        .filter(|filter| {
            let count = sources.iter().filter(|source| filter.matches(source)).count();
            count >= 1 && count < total
        })
        .collect()
}

/// Whether `source` satisfies every active filter (empty `active` matches everything).
pub fn matches_filters(source: &MediaSource, active: &[SourceFilter]) -> bool {
    active.iter().all(|filter| filter.matches(source))
}

/// Builds scannable badges describing `source`: resolution, HDR/DV, video codec, default audio,
/// size, bitrate, Direct/Transcode status, and unverified-probe indicator.
pub fn source_badges(source: &MediaSource) -> Vec<Badge> {
    let mut badges = Vec::new();

    if let Some(res) = resolution_label(source) {
        badges.push(Badge::new(res, BadgeTone::Neutral));
    }
    if let Some(hdr) = hdr_label(source) {
        badges.push(Badge::new(hdr, BadgeTone::Highlight));
    }
    if let Some(codec) = video_codec_label(source) {
        badges.push(Badge::new(codec, BadgeTone::Neutral));
    }
    if let Some(audio) = audio_summary_label(source) {
        badges.push(Badge::new(audio, BadgeTone::Neutral));
    }
    if let Some(size) = source.size.and_then(format_size) {
        badges.push(Badge::new(size, BadgeTone::Muted));
    }
    if let Some(bitrate) = source.bitrate.and_then(format_bitrate) {
        badges.push(Badge::new(bitrate, BadgeTone::Muted));
    }
    if source.supports_direct_play {
        badges.push(Badge::new("Direct", BadgeTone::Accent));
    } else {
        badges.push(Badge::new("Transcode", BadgeTone::Warn));
    }
    if source.probe_unverified {
        badges.push(Badge::new("Unverified", BadgeTone::Muted));
    }

    let kind_label = match source.provenance.kind {
        Some(SourceKind::Local) => {
            badges.push(Badge::new("Local", BadgeTone::Accent));
            Some("Local")
        }
        Some(SourceKind::Debrid) => {
            badges.push(Badge::new("Debrid", BadgeTone::Neutral));
            Some("Debrid")
        }
        Some(SourceKind::Usenet) => {
            badges.push(Badge::new("Usenet", BadgeTone::Neutral));
            Some("Usenet")
        }
        Some(SourceKind::Torrent) => {
            badges.push(Badge::new("Torrent", BadgeTone::Neutral));
            Some("Torrent")
        }
        Some(SourceKind::Http) | None => None,
    };
    match source.provenance.cached {
        Some(true) => badges.push(Badge::new("Cached", BadgeTone::Accent)),
        Some(false) => badges.push(Badge::new("Uncached", BadgeTone::Warn)),
        None => {}
    }
    if let Some(addon) = source.provenance.addon.as_deref().map(str::trim).filter(|s| !s.is_empty())
        && !kind_label.is_some_and(|k| k.eq_ignore_ascii_case(addon))
    {
        badges.push(Badge::new(truncate_badge_label(addon, 20), BadgeTone::Muted));
    }
    if let Some(seeds) = source.provenance.seeders.filter(|&n| n > 0) {
        badges.push(Badge::new(format!("{seeds} seeds"), BadgeTone::Muted));
    }

    badges
}

fn truncate_badge_label(raw: &str, max_chars: usize) -> String {
    let mut chars = raw.chars();
    let taken: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        let mut short: String = raw.chars().take(max_chars.saturating_sub(1)).collect();
        short.push('…');
        short
    } else {
        taken
    }
}

fn primary_video(source: &MediaSource) -> Option<&MediaStream> {
    source
        .media_streams
        .iter()
        .find(|s| s.type_ == MediaStreamType::Video && s.is_default)
        .or_else(|| source.media_streams.iter().find(|s| s.type_ == MediaStreamType::Video))
}

fn primary_audio(source: &MediaSource) -> Option<&MediaStream> {
    source
        .media_streams
        .iter()
        .find(|s| s.type_ == MediaStreamType::Audio && s.is_default)
        .or_else(|| source.media_streams.iter().find(|s| s.type_ == MediaStreamType::Audio))
}

pub(crate) fn resolution_label(source: &MediaSource) -> Option<&'static str> {
    let video = primary_video(source)?;
    let w = video.width.unwrap_or(0);
    let h = video.height.unwrap_or(0);
    if w <= 0 && h <= 0 {
        return None;
    }
    if w >= 3800 || h >= 2000 {
        Some("4K")
    } else if w >= 2500 || h >= 1400 {
        Some("1440p")
    } else if w >= 1900 || h >= 1000 {
        Some("1080p")
    } else if w >= 1200 || h >= 700 {
        Some("720p")
    } else {
        Some("SD")
    }
}

pub(crate) fn hdr_label(source: &MediaSource) -> Option<String> {
    let video = primary_video(source)?;
    if let Some(profile) = video.dv_profile {
        return Some(match profile {
            7 => "DV P7".to_owned(),
            8 => "DV P8".to_owned(),
            5 => "DV P5".to_owned(),
            p if p > 0 => format!("DV P{p}"),
            _ => "DV".to_owned(),
        });
    }
    let range_type = video.video_range_type.as_deref().unwrap_or("").to_ascii_lowercase();
    if range_type.contains("dovi") || range_type.contains("dolby") {
        return Some("DV".to_owned());
    }
    if video.hdr10_plus || range_type.contains("hdr10plus") || range_type.contains("hdr10+") {
        return Some("HDR10+".to_owned());
    }
    if range_type.contains("hlg") {
        return Some("HLG".to_owned());
    }
    if range_type.contains("hdr10") || range_type.contains("hdr") {
        return Some("HDR10".to_owned());
    }
    if video.video_range.as_deref().is_some_and(|r| r.eq_ignore_ascii_case("hdr")) {
        return Some("HDR10".to_owned());
    }
    None
}

pub(crate) fn video_codec_label(source: &MediaSource) -> Option<String> {
    let codec = primary_video(source)?.codec.as_deref()?.trim();
    if codec.is_empty() {
        return None;
    }
    let normalized = match codec.to_ascii_lowercase().as_str() {
        "hevc" | "h265" | "h.265" | "x265" | "hev1" | "hvc1" => "HEVC".to_owned(),
        "h264" | "h.264" | "avc" | "avc1" | "x264" => "H.264".to_owned(),
        "av1" | "av01" => "AV1".to_owned(),
        "vp9" | "vp09" => "VP9".to_owned(),
        "vp8" => "VP8".to_owned(),
        "mpeg2video" | "mpeg2" => "MPEG-2".to_owned(),
        "mpeg4" => "MPEG-4".to_owned(),
        "vc1" | "vc-1" => "VC-1".to_owned(),
        _ => codec.to_ascii_uppercase(),
    };
    Some(normalized)
}

pub(crate) fn audio_codec_label(stream: &MediaStream) -> Option<String> {
    let raw_codec = stream.codec.as_deref().unwrap_or("").trim();
    let title_lower = stream
        .display_title
        .as_deref()
        .or(stream.title.as_deref())
        .unwrap_or("")
        .to_ascii_lowercase();
    let is_atmos = stream
        .audio_spatial_format
        .as_deref()
        .is_some_and(|f| f.to_ascii_lowercase().contains("atmos"))
        || title_lower.contains("atmos");

    let codec_lower = raw_codec.to_ascii_lowercase();
    let base = match codec_lower.as_str() {
        "" => None,
        "truehd" => Some("TrueHD".to_owned()),
        "dts-hd" | "dtshd" | "dts_hd" | "dts-hd ma" | "dts-hd hra" => Some("DTS-HD".to_owned()),
        "dts" => {
            if title_lower.contains("dts-hd") || title_lower.contains("dts:x") || title_lower.contains("ma") {
                Some("DTS-HD".to_owned())
            } else {
                Some("DTS".to_owned())
            }
        }
        "eac3" | "ec-3" | "e-ac-3" | "dd+" | "ddp" => Some("EAC3".to_owned()),
        "ac3" | "ac-3" | "dd" => Some("AC3".to_owned()),
        "aac" => Some("AAC".to_owned()),
        "flac" => Some("FLAC".to_owned()),
        "opus" => Some("Opus".to_owned()),
        "mp3" => Some("MP3".to_owned()),
        "vorbis" => Some("Vorbis".to_owned()),
        other if other.starts_with("pcm") => Some("PCM".to_owned()),
        _ => Some(raw_codec.to_ascii_uppercase()),
    };

    match (base, is_atmos) {
        (Some(codec), true) => Some(format!("{codec} Atmos")),
        (Some(codec), false) => Some(codec),
        (None, true) => Some("Atmos".to_owned()),
        (None, false) => None,
    }
}

pub(crate) fn primary_audio_codec_label(source: &MediaSource) -> Option<String> {
    primary_audio(source).and_then(audio_codec_label)
}

fn channel_label(stream: &MediaStream) -> Option<String> {
    if let Some(layout) = stream.channel_layout.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let lower = layout.to_ascii_lowercase();
        let cleaned = lower.split('(').next().unwrap_or(&lower).trim();
        let mapped = match cleaned {
            "stereo" => "2.0",
            "mono" => "1.0",
            "quad" => "4.0",
            other => other,
        };
        if mapped.contains('.') {
            return Some(mapped.to_owned());
        }
    }
    match stream.channels {
        Some(8) => Some("7.1".to_owned()),
        Some(7) => Some("6.1".to_owned()),
        Some(6) => Some("5.1".to_owned()),
        Some(3) => Some("2.1".to_owned()),
        Some(2) => Some("2.0".to_owned()),
        Some(1) => Some("1.0".to_owned()),
        Some(n) if n > 0 => Some(format!("{n}ch")),
        _ => None,
    }
}

pub(crate) fn audio_summary_label(source: &MediaSource) -> Option<String> {
    let audio = primary_audio(source)?;
    let codec = audio_codec_label(audio);
    let channels = channel_label(audio);
    match (codec, channels) {
        (Some(codec), Some(ch)) => Some(format!("{codec} {ch}")),
        (Some(codec), None) => Some(codec),
        (None, Some(ch)) => Some(ch),
        (None, None) => None,
    }
}

fn format_size(bytes: i64) -> Option<String> {
    if bytes <= 0 {
        return None;
    }
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        Some(format!("{:.1} GB", b / GIB))
    } else if b >= MIB {
        Some(format!("{:.0} MB", b / MIB))
    } else {
        Some(format!("{:.0} KB", (b / KIB).max(1.0)))
    }
}

fn format_bitrate(bps: i64) -> Option<String> {
    if bps <= 0 {
        return None;
    }
    if bps >= 1_000_000 {
        Some(format!("{:.1} Mbps", bps as f64 / 1_000_000.0))
    } else if bps >= 1_000 {
        Some(format!("{} Kbps", (bps + 500) / 1_000))
    } else {
        Some(format!("{bps} bps"))
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;

    fn empty_stream(index: i64, type_: MediaStreamType) -> MediaStream {
        MediaStream {
            index,
            title: None,
            display_title: None,
            type_,
            bit_rate: None,
            dv_profile: None,
            width: None,
            height: None,
            codec: None,
            video_range: None,
            video_range_type: None,
            hdr10_plus: false,
            channels: None,
            channel_layout: None,
            audio_spatial_format: None,
            language: None,
            is_default: false,
            is_forced: false,
            is_hearing_impaired: false,
            is_original: false,
        }
    }

    fn base_source(name: &str, streams: Vec<MediaStream>) -> MediaSource {
        MediaSource {
            id: Uuid::new_v4(),
            name: name.to_owned(),
            media_streams: streams,
            size: None,
            bitrate: None,
            container: Some("mkv".to_owned()),
            supports_direct_play: true,
            transcoding_reasons: Vec::new(),
            probe_unverified: false,
            required_http_headers: Vec::new(),
            provenance: crate::media::StreamProvenance::default(),
            media_attachments: Vec::new(),
        }
    }

    #[test]
    fn four_k_dv_p7_truehd_atmos_badges() {
        let mut video = empty_stream(0, MediaStreamType::Video);
        video.width = Some(3840);
        video.height = Some(1600); // cinema-cropped 4K
        video.codec = Some("hevc".to_owned());
        video.dv_profile = Some(7);
        video.video_range = Some("HDR".to_owned());
        video.video_range_type = Some("DOVIWithHDR10".to_owned());
        video.is_default = true;

        let mut audio = empty_stream(1, MediaStreamType::Audio);
        audio.codec = Some("truehd".to_owned());
        audio.channels = Some(8);
        audio.channel_layout = Some("7.1".to_owned());
        audio.audio_spatial_format = Some("DolbyAtmos".to_owned());
        audio.is_default = true;

        let mut source = base_source("Remux 4K", vec![video, audio]);
        source.size = Some((18.4 * 1024.0 * 1024.0 * 1024.0) as i64);
        source.bitrate = Some(24_100_000);

        let badges = source_badges(&source);
        assert_eq!(
            badges,
            vec![
                Badge::new("4K", BadgeTone::Neutral),
                Badge::new("DV P7", BadgeTone::Highlight),
                Badge::new("HEVC", BadgeTone::Neutral),
                Badge::new("TrueHD Atmos 7.1", BadgeTone::Neutral),
                Badge::new("18.4 GB", BadgeTone::Muted),
                Badge::new("24.1 Mbps", BadgeTone::Muted),
                Badge::new("Direct", BadgeTone::Accent),
            ]
        );
    }

    #[test]
    fn hd_1080p_sdr_aac_badges() {
        let mut video = empty_stream(0, MediaStreamType::Video);
        video.width = Some(1920);
        video.height = Some(1080);
        video.codec = Some("h264".to_owned());
        video.video_range = Some("SDR".to_owned());
        video.video_range_type = Some("SDR".to_owned());

        let mut audio = empty_stream(1, MediaStreamType::Audio);
        audio.codec = Some("aac".to_owned());
        audio.channels = Some(2);
        audio.channel_layout = Some("stereo".to_owned());

        let mut source = base_source("WEB-DL 1080p", vec![video, audio]);
        source.size = Some(850 * 1024 * 1024);
        source.bitrate = Some(4_500_000);

        let badges = source_badges(&source);
        assert_eq!(
            badges,
            vec![
                Badge::new("1080p", BadgeTone::Neutral),
                Badge::new("H.264", BadgeTone::Neutral),
                Badge::new("AAC 2.0", BadgeTone::Neutral),
                Badge::new("850 MB", BadgeTone::Muted),
                Badge::new("4.5 Mbps", BadgeTone::Muted),
                Badge::new("Direct", BadgeTone::Accent),
            ]
        );
    }

    #[test]
    fn unverified_and_transcode_only_badges() {
        let mut video = empty_stream(0, MediaStreamType::Video);
        video.width = Some(1280);
        video.height = Some(720);
        video.codec = Some("av1".to_owned());
        video.hdr10_plus = true;

        let mut audio = empty_stream(1, MediaStreamType::Audio);
        audio.codec = Some("dts".to_owned());
        audio.display_title = Some("English DTS-HD MA 5.1".to_owned());
        audio.channels = Some(6);

        let mut source = base_source("FilenameGuess", vec![video, audio]);
        source.supports_direct_play = false;
        source.probe_unverified = true;

        let badges = source_badges(&source);
        assert_eq!(
            badges,
            vec![
                Badge::new("720p", BadgeTone::Neutral),
                Badge::new("HDR10+", BadgeTone::Highlight),
                Badge::new("AV1", BadgeTone::Neutral),
                Badge::new("DTS-HD 5.1", BadgeTone::Neutral),
                Badge::new("Transcode", BadgeTone::Warn),
                Badge::new("Unverified", BadgeTone::Muted),
            ]
        );
    }

    #[test]
    fn hdr_variants_and_size_bitrate_formatting() {
        let mut hlg = empty_stream(0, MediaStreamType::Video);
        hlg.width = Some(2560);
        hlg.height = Some(1440);
        hlg.codec = Some("vp9".to_owned());
        hlg.video_range_type = Some("HLG".to_owned());
        let mut src_hlg = base_source("HLG", vec![hlg]);
        src_hlg.bitrate = Some(750_000);
        let labels: Vec<String> = source_badges(&src_hlg).into_iter().map(|b| b.label).collect();
        assert_eq!(labels, vec!["1440p", "HLG", "VP9", "750 Kbps", "Direct"]);

        let mut dv5 = empty_stream(0, MediaStreamType::Video);
        dv5.width = Some(720);
        dv5.height = Some(480);
        dv5.dv_profile = Some(5);
        let src_dv5 = base_source("DV5", vec![dv5]);
        let labels: Vec<String> = source_badges(&src_dv5).into_iter().map(|b| b.label).collect();
        assert_eq!(labels, vec!["SD", "DV P5", "Direct"]);

        let mut dv_generic = empty_stream(0, MediaStreamType::Video);
        dv_generic.video_range_type = Some("DOVI".to_owned());
        let src_dv = base_source("DV", vec![dv_generic]);
        assert!(source_badges(&src_dv).contains(&Badge::new("DV", BadgeTone::Highlight)));
    }

    #[test]
    fn available_filters_strictly_partitions_sources() {
        let mut v4k = empty_stream(0, MediaStreamType::Video);
        v4k.width = Some(3840);
        v4k.height = Some(2160);
        v4k.video_range_type = Some("HDR10".to_owned());
        let s4k = base_source("4K HDR Direct", vec![v4k]);

        let mut v1080 = empty_stream(0, MediaStreamType::Video);
        v1080.width = Some(1920);
        v1080.height = Some(1080);
        v1080.video_range = Some("SDR".to_owned());
        let mut s1080 = base_source("1080p SDR Transcode", vec![v1080]);
        s1080.supports_direct_play = false;

        // Single source never partitions.
        assert!(available_filters(std::slice::from_ref(&s4k)).is_empty());

        // Two distinct sources partition across all four filters.
        let both = vec![s4k.clone(), s1080.clone()];
        assert_eq!(
            available_filters(&both),
            vec![SourceFilter::FourK, SourceFilter::Hd1080, SourceFilter::Hdr, SourceFilter::DirectPlay]
        );

        // If both are Direct Play, DirectPlay does not strictly partition and is excluded.
        let mut s1080_direct = s1080.clone();
        s1080_direct.supports_direct_play = true;
        assert_eq!(
            available_filters(&[s4k.clone(), s1080_direct]),
            vec![SourceFilter::FourK, SourceFilter::Hd1080, SourceFilter::Hdr]
        );

        // Filter matching checks all active predicates.
        assert!(matches_filters(&s4k, &[]));
        assert!(matches_filters(&s4k, &[SourceFilter::FourK, SourceFilter::Hdr, SourceFilter::DirectPlay]));
        assert!(!matches_filters(&s4k, &[SourceFilter::Hd1080]));
        assert!(matches_filters(&s1080, &[SourceFilter::Hd1080]));
        assert!(!matches_filters(&s1080, &[SourceFilter::Hd1080, SourceFilter::DirectPlay]));
    }

    #[test]
    fn provenance_badges_and_cached_local_filters() {
        use crate::media::StreamProvenance;

        let mut local = base_source("Local 4K", vec![]);
        local.provenance = StreamProvenance {
            kind: Some(SourceKind::Local),
            cached: None,
            addon: Some("Local".to_owned()),
            release_group: Some("NTb".to_owned()),
            seeders: None,
        };
        let local_badges = source_badges(&local);
        assert!(local_badges.contains(&Badge::new("Local", BadgeTone::Accent)));
        // Addon "Local" should not duplicate the "Local" source-kind badge.
        assert_eq!(local_badges.iter().filter(|b| b.label == "Local").count(), 1);

        let mut debrid_cached = base_source("RD Cached", vec![]);
        debrid_cached.provenance = StreamProvenance {
            kind: Some(SourceKind::Debrid),
            cached: Some(true),
            addon: Some("VeryLongAIOStreamsAddonName".to_owned()),
            release_group: Some("FLUX".to_owned()),
            seeders: Some(0),
        };
        let rd_badges = source_badges(&debrid_cached);
        assert!(rd_badges.contains(&Badge::new("Debrid", BadgeTone::Neutral)));
        assert!(rd_badges.contains(&Badge::new("Cached", BadgeTone::Accent)));
        assert!(!rd_badges.iter().any(|b| b.label.contains("seeds")));
        let addon_badge = rd_badges.iter().find(|b| b.label.starts_with("VeryLong")).unwrap();
        assert!(addon_badge.label.chars().count() <= 20);
        assert!(addon_badge.label.ends_with('…'));

        let mut torrent_uncached = base_source("Torrent Uncached", vec![]);
        torrent_uncached.provenance = StreamProvenance {
            kind: Some(SourceKind::Torrent),
            cached: Some(false),
            addon: Some("Torrentio".to_owned()),
            release_group: None,
            seeders: Some(42),
        };
        let t_badges = source_badges(&torrent_uncached);
        assert!(t_badges.contains(&Badge::new("Torrent", BadgeTone::Neutral)));
        assert!(t_badges.contains(&Badge::new("Uncached", BadgeTone::Warn)));
        assert!(t_badges.contains(&Badge::new("Torrentio", BadgeTone::Muted)));
        assert!(t_badges.contains(&Badge::new("42 seeds", BadgeTone::Muted)));

        let list = vec![local.clone(), debrid_cached.clone(), torrent_uncached.clone()];
        let filters = available_filters(&list);
        assert!(filters.contains(&SourceFilter::Cached));
        assert!(filters.contains(&SourceFilter::Local));
        assert!(matches_filters(&debrid_cached, &[SourceFilter::Cached]));
        assert!(!matches_filters(&torrent_uncached, &[SourceFilter::Cached]));
        assert!(matches_filters(&local, &[SourceFilter::Local]));
        assert!(!matches_filters(&debrid_cached, &[SourceFilter::Local]));
    }
}
