//! Pure failover state machine (NuvioTV `STREAM_FALLBACK.md` invariants) and cross-episode
//! binge-matching signature. Wired into player execution in Wave 1B.

#![allow(dead_code)]

use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex};

use uuid::Uuid;

use super::badges::{hdr_label, primary_audio_codec_label, resolution_label, video_codec_label};
use crate::media::MediaSource;

pub const DEFAULT_MAX_FAILOVER_ATTEMPTS: usize = 4;

#[derive(Clone, Debug, PartialEq)]
pub struct FailoverNext {
    pub source: MediaSource,
    pub attempt: usize,
    pub max_attempts: usize,
    pub resume_ms: Option<f64>,
    pub paused: bool,
}

#[derive(Clone, Debug)]
pub struct FailoverSession {
    item_id: Uuid,
    ordered_sources: Vec<MediaSource>,
    cursor: usize,
    failed_ids: HashSet<Uuid>,
    attempts: usize,
    max_attempts: usize,
    cancelled: bool,
}

impl FailoverSession {
    /// Starts a failover session over `ordered_sources` (in displayed/filtered order), deduplicated
    /// by `source.id`, placing the cursor immediately after `initial_source_id` so failover moves
    /// strictly forward and never wraps backwards.
    pub fn new(
        item_id: Uuid,
        ordered_sources: Vec<MediaSource>,
        initial_source_id: Option<Uuid>,
        max_attempts: usize,
    ) -> Self {
        let mut seen = HashSet::new();
        let mut deduped = Vec::with_capacity(ordered_sources.len());
        for source in ordered_sources {
            if seen.insert(source.id) {
                deduped.push(source);
            }
        }

        let mut failed_ids = HashSet::new();
        let cursor = match initial_source_id {
            Some(id) => {
                failed_ids.insert(id);
                deduped.iter().position(|s| s.id == id).map_or(0, |pos| pos + 1)
            }
            None => 0,
        };

        Self {
            item_id,
            ordered_sources: deduped,
            cursor,
            failed_ids,
            attempts: 0,
            max_attempts,
            cancelled: false,
        }
    }

    /// Selects the next untried source on playback error, enforcing budget, forward-only order,
    /// deduplication, cancellation, natural-EOF exclusion, and position/pause preservation.
    pub fn next_on_error(
        &mut self,
        failed_source_id: Option<Uuid>,
        position_ms: f64,
        paused: bool,
        is_natural_eof: bool,
    ) -> Option<FailoverNext> {
        if self.cancelled || is_natural_eof || self.attempts >= self.max_attempts {
            return None;
        }
        if let Some(id) = failed_source_id {
            self.failed_ids.insert(id);
        }

        while self.cursor < self.ordered_sources.len() {
            let candidate = &self.ordered_sources[self.cursor];
            self.cursor += 1;
            if self.failed_ids.contains(&candidate.id) {
                continue;
            }
            self.failed_ids.insert(candidate.id);
            self.attempts += 1;
            let resume_ms = (position_ms.is_finite() && position_ms > 0.0).then_some(position_ms);
            return Some(FailoverNext {
                source: candidate.clone(),
                attempt: self.attempts,
                max_attempts: self.max_attempts,
                resume_ms,
                paused,
            });
        }

        None
    }

    pub fn cancel(&mut self) {
        self.cancelled = true;
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled
    }

    pub fn belongs_to(&self, item_id: Uuid) -> bool {
        self.item_id == item_id
    }
}

/// Characteristics of the version a viewer chose, used to pick the closest match on the next
/// episode during binge playback.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BingeSignature {
    pub resolution: Option<String>,
    pub hdr: Option<String>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub container: Option<String>,
    pub release_group: Option<String>,
    pub addon: Option<String>,
}

impl BingeSignature {
    pub fn from_source(source: &MediaSource) -> Self {
        let norm = |value: &Option<String>| {
            value
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_ascii_lowercase)
        };
        Self {
            resolution: resolution_label(source).map(str::to_owned),
            hdr: hdr_label(source),
            video_codec: video_codec_label(source),
            audio_codec: primary_audio_codec_label(source),
            container: norm(&source.container),
            release_group: norm(&source.provenance.release_group),
            addon: norm(&source.provenance.addon),
        }
    }

    fn score(&self, other: &Self) -> u32 {
        let mut total = 0u32;
        if self.resolution.is_some() && self.resolution == other.resolution {
            total += 40;
        }
        if self.release_group.is_some() && self.release_group == other.release_group {
            total += 40;
        }
        if self.hdr.is_some() && self.hdr == other.hdr {
            total += 30;
        }
        if self.video_codec.is_some() && self.video_codec == other.video_codec {
            total += 20;
        }
        if self.addon.is_some() && self.addon == other.addon {
            total += 20;
        }
        if self.audio_codec.is_some() && self.audio_codec == other.audio_codec {
            total += 15;
        }
        if self.container.is_some() && self.container == other.container {
            total += 10;
        }
        // Tie-break SDR-to-SDR ahead of SDR-to-HDR only when another attribute already matched.
        if total > 0 && self.hdr.is_none() && other.hdr.is_none() {
            total += 5;
        }
        total
    }
}

/// Returns the index in `sources` that best matches `sig`, if any source scores above 0.
pub fn best_binge_match(sig: &BingeSignature, sources: &[MediaSource]) -> Option<usize> {
    let mut best: Option<(usize, u32)> = None;
    for (idx, source) in sources.iter().enumerate() {
        let score = sig.score(&BingeSignature::from_source(source));
        if score == 0 {
            continue;
        }
        if best.is_none_or(|(_, best_score)| score > best_score) {
            best = Some((idx, score));
        }
    }
    best.map(|(idx, _)| idx)
}

static BINGE_SIGNATURES: LazyLock<Mutex<HashMap<Uuid, BingeSignature>>> = LazyLock::new(Default::default);

/// Remembers the chosen version signature for `series_id` so subsequent episodes prefer a matching
/// version.
pub fn remember_binge_signature(series_id: Uuid, source: &MediaSource) {
    if let Ok(mut map) = BINGE_SIGNATURES.lock() {
        map.insert(series_id, BingeSignature::from_source(source));
    }
}

/// Selects the best binge-matched source for `series_id` if a signature was remembered, falling
/// back to the first source in `sources`.
pub fn pick_binge_source(series_id: Option<Uuid>, sources: &[MediaSource]) -> Option<MediaSource> {
    if let Some(series_id) = series_id {
        let sig = BINGE_SIGNATURES.lock().ok().and_then(|map| map.get(&series_id).cloned());
        if let Some(sig) = sig
            && let Some(idx) = best_binge_match(&sig, sources)
        {
            return sources.get(idx).cloned();
        }
    }
    sources.first().cloned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::{MediaStream, MediaStreamType};

    fn make_source(
        id: Uuid,
        name: &str,
        width: Option<i64>,
        height: Option<i64>,
        dv_profile: Option<i64>,
        video_codec: Option<&str>,
        audio_codec: Option<&str>,
        container: Option<&str>,
    ) -> MediaSource {
        let mut streams = Vec::new();
        if width.is_some() || height.is_some() || dv_profile.is_some() || video_codec.is_some() {
            streams.push(MediaStream {
                index: 0,
                title: None,
                display_title: None,
                type_: MediaStreamType::Video,
                bit_rate: None,
                dv_profile,
                width,
                height,
                codec: video_codec.map(str::to_owned),
                video_range: None,
                video_range_type: None,
                hdr10_plus: false,
                channels: None,
                channel_layout: None,
                audio_spatial_format: None,
                language: None,
                is_default: true,
                is_forced: false,
                is_hearing_impaired: false,
                is_original: false,
            });
        }
        if let Some(ac) = audio_codec {
            streams.push(MediaStream {
                index: 1,
                title: None,
                display_title: None,
                type_: MediaStreamType::Audio,
                bit_rate: None,
                dv_profile: None,
                width: None,
                height: None,
                codec: Some(ac.to_owned()),
                video_range: None,
                video_range_type: None,
                hdr10_plus: false,
                channels: Some(6),
                channel_layout: Some("5.1".to_owned()),
                audio_spatial_format: None,
                language: None,
                is_default: true,
                is_forced: false,
                is_hearing_impaired: false,
                is_original: false,
            });
        }
        MediaSource {
            id,
            name: name.to_owned(),
            media_streams: streams,
            size: None,
            bitrate: None,
            container: container.map(str::to_owned),
            supports_direct_play: true,
            transcoding_reasons: Vec::new(),
            probe_unverified: false,
            required_http_headers: Vec::new(),
            provenance: crate::media::StreamProvenance::default(),
            media_attachments: Vec::new(),
        }
    }

    fn named(name: &str) -> MediaSource {
        make_source(Uuid::new_v4(), name, None, None, None, None, None, None)
    }

    #[test]
    fn enforces_max_attempts_budget() {
        let item = Uuid::new_v4();
        let sources: Vec<MediaSource> = (0..6).map(|i| named(&format!("s{i}"))).collect();
        let initial = sources[0].id;
        let mut session = FailoverSession::new(item, sources.clone(), Some(initial), 2);

        let first = session.next_on_error(Some(initial), 12_500.0, false, false).unwrap();
        assert_eq!(first.source.id, sources[1].id);
        assert_eq!(first.attempt, 1);
        assert_eq!(first.max_attempts, 2);

        let second = session.next_on_error(Some(sources[1].id), 12_500.0, false, false).unwrap();
        assert_eq!(second.source.id, sources[2].id);
        assert_eq!(second.attempt, 2);

        // Budget exhausted even though sources[3..] remain.
        assert!(session.next_on_error(Some(sources[2].id), 12_500.0, false, false).is_none());
    }

    #[test]
    fn moves_strictly_forward_without_wrapping() {
        let item = Uuid::new_v4();
        let s0 = named("s0");
        let s1 = named("s1");
        let s2 = named("s2");
        let mut session = FailoverSession::new(
            item,
            vec![s0.clone(), s1.clone(), s2.clone()],
            Some(s1.id),
            DEFAULT_MAX_FAILOVER_ATTEMPTS,
        );

        let next = session.next_on_error(Some(s1.id), 0.0, false, false).unwrap();
        assert_eq!(next.source.id, s2.id);
        assert_eq!(next.resume_ms, None);

        // Must NOT wrap back to s0.
        assert!(session.next_on_error(Some(s2.id), 0.0, false, false).is_none());
    }

    #[test]
    fn deduplicates_ids_and_skips_already_failed() {
        let item = Uuid::new_v4();
        let s0 = named("s0");
        let s1 = named("s1");
        let s1_dup = s1.clone();
        let s2 = named("s2");
        let mut session = FailoverSession::new(
            item,
            vec![s0.clone(), s1.clone(), s1_dup, s2.clone()],
            Some(s0.id),
            DEFAULT_MAX_FAILOVER_ATTEMPTS,
        );

        // Mark s1 as failed before stepping.
        let next = session.next_on_error(Some(s1.id), 5_000.0, false, false).unwrap();
        assert_eq!(next.source.id, s2.id);
        assert!(session.next_on_error(Some(s2.id), 5_000.0, false, false).is_none());
    }

    #[test]
    fn preserves_position_and_paused_state() {
        let item = Uuid::new_v4();
        let s0 = named("s0");
        let s1 = named("s1");
        let s2 = named("s2");
        let mut session = FailoverSession::new(item, vec![s0.clone(), s1.clone(), s2.clone()], Some(s0.id), 4);

        let n1 = session.next_on_error(Some(s0.id), 42_123.5, true, false).unwrap();
        assert_eq!(n1.resume_ms, Some(42_123.5));
        assert!(n1.paused);

        let n2 = session.next_on_error(Some(s1.id), 0.0, false, false).unwrap();
        assert_eq!(n2.resume_ms, None);
        assert!(!n2.paused);
    }

    #[test]
    fn cancel_and_natural_eof_stop_failover() {
        let item = Uuid::new_v4();
        let s0 = named("s0");
        let s1 = named("s1");
        let s2 = named("s2");
        let mut session = FailoverSession::new(item, vec![s0.clone(), s1.clone(), s2.clone()], Some(s0.id), 4);

        // Natural EOF never fails over, and does not consume cursor or budget.
        assert!(session.next_on_error(Some(s0.id), 60_000.0, false, true).is_none());
        let after_eof = session.next_on_error(Some(s0.id), 60_000.0, false, false).unwrap();
        assert_eq!(after_eof.source.id, s1.id);

        assert!(!session.is_cancelled());
        session.cancel();
        assert!(session.is_cancelled());
        assert!(session.next_on_error(Some(s1.id), 60_000.0, false, false).is_none());
    }

    #[test]
    fn isolates_episode_boundary() {
        let ep1 = Uuid::new_v4();
        let ep2 = Uuid::new_v4();
        let session = FailoverSession::new(ep1, vec![named("a"), named("b")], None, 4);
        assert!(session.belongs_to(ep1));
        assert!(!session.belongs_to(ep2));
    }

    #[test]
    fn binge_signature_picks_closest_match() {
        let preferred = make_source(
            Uuid::new_v4(),
            "Ep1 4K DV P8",
            Some(3840),
            Some(2160),
            Some(8),
            Some("hevc"),
            Some("eac3"),
            Some("mkv"),
        );
        let sig = BingeSignature::from_source(&preferred);

        let ep2_1080 = make_source(
            Uuid::new_v4(),
            "Ep2 1080p",
            Some(1920),
            Some(1080),
            None,
            Some("h264"),
            Some("aac"),
            Some("mp4"),
        );
        let ep2_4k_sdr = make_source(
            Uuid::new_v4(),
            "Ep2 4K SDR",
            Some(3840),
            Some(2160),
            None,
            Some("hevc"),
            Some("aac"),
            Some("mkv"),
        );
        let ep2_4k_dv8 = make_source(
            Uuid::new_v4(),
            "Ep2 4K DV P8",
            Some(3840),
            Some(2160),
            Some(8),
            Some("hevc"),
            Some("eac3"),
            Some("mkv"),
        );

        assert_eq!(best_binge_match(&sig, &[ep2_1080.clone(), ep2_4k_sdr, ep2_4k_dv8]), Some(2));

        // Completely unrelated source scores 0 -> None.
        assert_eq!(best_binge_match(&sig, &[ep2_1080]), None);

        // Empty sources also score 0 -> None.
        let empty = named("empty");
        assert_eq!(best_binge_match(&BingeSignature::from_source(&empty), &[named("other")]), None);
    }

    #[test]
    fn binge_signature_locks_onto_release_group_and_addon() {
        use crate::media::{SourceKind, StreamProvenance};

        let mut ep1 = make_source(
            Uuid::new_v4(),
            "Show.S01E01.2160p.WEB-DL-FLUX.mkv",
            Some(3840),
            Some(2160),
            Some(8),
            Some("hevc"),
            Some("eac3"),
            Some("mkv"),
        );
        ep1.provenance = StreamProvenance {
            kind: Some(SourceKind::Debrid),
            cached: Some(true),
            addon: Some("Comet".to_owned()),
            release_group: Some("FLUX".to_owned()),
            seeders: None,
        };
        let sig = BingeSignature::from_source(&ep1);

        let mut ep2_other_group = make_source(
            Uuid::new_v4(),
            "Show.S01E02.2160p.WEB-DL-NTb.mkv",
            Some(3840),
            Some(2160),
            Some(8),
            Some("hevc"),
            Some("eac3"),
            Some("mkv"),
        );
        ep2_other_group.provenance = StreamProvenance {
            kind: Some(SourceKind::Debrid),
            cached: Some(true),
            addon: Some("Comet".to_owned()),
            release_group: Some("NTb".to_owned()),
            seeders: None,
        };

        let mut ep2_same_group_other_addon = make_source(
            Uuid::new_v4(),
            "Show.S01E02.2160p.WEB-DL-FLUX.mkv",
            Some(3840),
            Some(2160),
            Some(8),
            Some("hevc"),
            Some("eac3"),
            Some("mkv"),
        );
        ep2_same_group_other_addon.provenance = StreamProvenance {
            kind: Some(SourceKind::Debrid),
            cached: Some(true),
            addon: Some("Torrentio".to_owned()),
            release_group: Some("flux".to_owned()),
            seeders: None,
        };

        let mut ep2_exact = ep2_same_group_other_addon.clone();
        ep2_exact.id = Uuid::new_v4();
        ep2_exact.provenance.addon = Some("comet".to_owned());

        // Same release group outweighs same addon alone.
        assert_eq!(
            best_binge_match(&sig, &[ep2_other_group.clone(), ep2_same_group_other_addon.clone()]),
            Some(1)
        );
        // Same release group + same addon beats same release group alone.
        assert_eq!(
            best_binge_match(&sig, &[ep2_other_group, ep2_same_group_other_addon, ep2_exact]),
            Some(2)
        );
    }
}
