//! Chapter navigation and Jellyfin 10.9+ Trickplay sprite-sheet math & parsing.

use uuid::Uuid;

#[derive(Clone, Debug, PartialEq)]
pub struct Chapter {
    pub name: String,
    pub start_ms: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TrickplayInfo {
    pub width: u32,
    pub height: u32,
    pub tile_width: u32,
    pub tile_height: u32,
    pub interval_ms: u64,
    pub thumbnail_count: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TrickplayTile {
    pub tile_index: u32,
    pub col: u32,
    pub row: u32,
    pub offset_x: u32,
    pub offset_y: u32,
    pub width: u32,
    pub height: u32,
}

/// Parses Jellyfin `Chapters: [{ Name, StartPositionTicks }]` from an item JSON object,
/// sorting ascending by `start_ms` and dropping negative or non-finite timestamps.
pub fn parse_chapters_from_json(value: &serde_json::Value) -> Vec<Chapter> {
    let Some(entries) = value
        .get("Chapters")
        .or_else(|| value.get("chapters"))
        .and_then(serde_json::Value::as_array)
    else {
        return Vec::new();
    };

    let mut chapters: Vec<Chapter> = entries
        .iter()
        .filter_map(|entry| {
            let ticks = entry
                .get("StartPositionTicks")
                .or_else(|| entry.get("startPositionTicks"))
                .and_then(|v| v.as_f64().or_else(|| v.as_i64().map(|n| n as f64)))?;
            let start_ms = ticks / 10_000.0;
            if !start_ms.is_finite() || start_ms < 0.0 {
                return None;
            }
            let name = entry
                .get("Name")
                .or_else(|| entry.get("name"))
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .unwrap_or("")
                .to_owned();
            Some(Chapter { name, start_ms })
        })
        .collect();

    chapters.sort_by(|a, b| a.start_ms.total_cmp(&b.start_ms));
    for (idx, chapter) in chapters.iter_mut().enumerate() {
        if chapter.name.is_empty() {
            chapter.name = format!("Chapter {}", idx + 1);
        }
    }
    chapters
}

fn json_u32(obj: &serde_json::Map<String, serde_json::Value>, keys: &[&str]) -> Option<u32> {
    keys.iter()
        .find_map(|key| obj.get(*key))
        .and_then(|v| v.as_u64().or_else(|| v.as_i64().and_then(|n| u64::try_from(n).ok())))
        .and_then(|n| u32::try_from(n).ok())
}

fn json_u64(obj: &serde_json::Map<String, serde_json::Value>, keys: &[&str]) -> Option<u64> {
    keys.iter()
        .find_map(|key| obj.get(*key))
        .and_then(|v| v.as_u64().or_else(|| v.as_i64().and_then(|n| u64::try_from(n).ok())))
}

/// Parses Jellyfin 10.9+ `Trickplay: { "<source_id>": { "<width>": { Width, Height, TileWidth,
/// TileHeight, Interval, ThumbnailCount } } }`, choosing the variant whose width is closest to 320px.
pub fn parse_trickplay_from_json(value: &serde_json::Value, media_source_id: Uuid) -> Option<TrickplayInfo> {
    let trickplay_map = value
        .get("Trickplay")
        .or_else(|| value.get("trickplay"))
        .and_then(serde_json::Value::as_object)?;

    let target_simple = media_source_id.simple().to_string();
    let source_variants = trickplay_map
        .iter()
        .find(|(key, _)| key.replace('-', "").eq_ignore_ascii_case(&target_simple))
        .and_then(|(_, variants)| variants.as_object())?;

    let mut best: Option<TrickplayInfo> = None;
    for (width_key, entry) in source_variants {
        let Some(obj) = entry.as_object() else { continue };
        let width = json_u32(obj, &["Width", "width"])
            .or_else(|| width_key.parse::<u32>().ok())
            .unwrap_or(0);
        let height = json_u32(obj, &["Height", "height"]).unwrap_or(0);
        let tile_width = json_u32(obj, &["TileWidth", "tileWidth"]).unwrap_or(0);
        let tile_height = json_u32(obj, &["TileHeight", "tileHeight"]).unwrap_or(0);
        let interval_ms = json_u64(obj, &["Interval", "interval"]).unwrap_or(0);
        let thumbnail_count = json_u32(obj, &["ThumbnailCount", "thumbnailCount"]).unwrap_or(0);

        if width == 0 || height == 0 || tile_width == 0 || tile_height == 0 || interval_ms == 0 || thumbnail_count == 0 {
            continue;
        }
        let candidate = TrickplayInfo {
            width,
            height,
            tile_width,
            tile_height,
            interval_ms,
            thumbnail_count,
        };
        let replace = match &best {
            None => true,
            Some(current) => {
                let cand_diff = candidate.width.abs_diff(320);
                let cur_diff = current.width.abs_diff(320);
                cand_diff < cur_diff || (cand_diff == cur_diff && candidate.width > current.width)
            }
        };
        if replace {
            best = Some(candidate);
        }
    }
    best
}

/// Computes the exact Trickplay sprite tile index, grid coordinates, and pixel offsets for
/// `pos_ms`, clamping safely within `[0, thumbnail_count - 1]`.
pub fn trickplay_tile_for_position(info: &TrickplayInfo, pos_ms: f64) -> Option<TrickplayTile> {
    if !pos_ms.is_finite()
        || info.width == 0
        || info.height == 0
        || info.tile_width == 0
        || info.tile_height == 0
        || info.interval_ms == 0
        || info.thumbnail_count == 0
    {
        return None;
    }
    let per_tile = info.tile_width.checked_mul(info.tile_height)?;
    if per_tile == 0 {
        return None;
    }
    let clamped_ms = pos_ms.max(0.0);
    let raw_index = (clamped_ms / info.interval_ms as f64).floor();
    let max_index = (info.thumbnail_count - 1) as u64;
    let thumb_index = if raw_index >= max_index as f64 {
        max_index as u32
    } else {
        (raw_index as u64).min(max_index) as u32
    };
    let tile_index = thumb_index / per_tile;
    let in_tile = thumb_index % per_tile;
    let row = in_tile / info.tile_width;
    let col = in_tile % info.tile_width;
    let offset_x = col.checked_mul(info.width)?;
    let offset_y = row.checked_mul(info.height)?;
    Some(TrickplayTile {
        tile_index,
        col,
        row,
        offset_x,
        offset_y,
        width: info.width,
        height: info.height,
    })
}

/// Maximum allowed Trickplay sprite-sheet dimension per axis (px) to prevent pathological memory
/// allocations or integer overflow from malformed server metadata.
pub const MAX_TRICKPLAY_SHEET_PX: u32 = 16_384;

/// Returns overflow-safe `(sheet_width_px, sheet_height_px)` for `info`, rejecting zero or
/// excessively large dimensions (`> MAX_TRICKPLAY_SHEET_PX` per axis).
pub fn checked_sheet_dimensions(info: &TrickplayInfo) -> Option<(u32, u32)> {
    let sheet_w = info.width.checked_mul(info.tile_width)?;
    let sheet_h = info.height.checked_mul(info.tile_height)?;
    if sheet_w == 0
        || sheet_h == 0
        || sheet_w > MAX_TRICKPLAY_SHEET_PX
        || sheet_h > MAX_TRICKPLAY_SHEET_PX
    {
        return None;
    }
    Some((sheet_w, sheet_h))
}

/// Builds the Jellyfin 10.9+ Trickplay tile image URL strictly via `url::Url` path/query builders.
/// Returns `None` if `base` is not a valid `http(s)` URL. Never log the returned string (it may
/// carry an `api_key` query parameter).
pub fn trickplay_tile_url(
    base: &str,
    item_id: Uuid,
    width: u32,
    tile_index: u32,
    media_source_id: Uuid,
    token: Option<&str>,
) -> Option<String> {
    let mut url = url::Url::parse(base.trim()).ok()?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return None;
    }
    url.set_query(None);
    url.set_fragment(None);
    {
        let mut segments = url.path_segments_mut().ok()?;
        segments.pop_if_empty();
        segments.push("Videos");
        segments.push(&item_id.to_string());
        segments.push("Trickplay");
        segments.push(&width.to_string());
        segments.push(&format!("{tile_index}.jpg"));
    }
    {
        let mut pairs = url.query_pairs_mut();
        pairs.append_pair("mediaSourceId", &media_source_id.simple().to_string());
        if let Some(tok) = token.filter(|t| !t.is_empty()) {
            pairs.append_pair("api_key", tok);
        }
    }
    Some(url.to_string())
}

/// Returns the index and chapter active at `pos_ms` (the latest chapter starting at or before `pos_ms`).
pub fn current_chapter(chapters: &[Chapter], pos_ms: f64) -> Option<(usize, &Chapter)> {
    if !pos_ms.is_finite() || chapters.is_empty() {
        return None;
    }
    chapters
        .iter()
        .enumerate()
        .filter(|(_, ch)| ch.start_ms.is_finite() && ch.start_ms <= pos_ms)
        .max_by(|(i1, c1), (i2, c2)| c1.start_ms.total_cmp(&c2.start_ms).then_with(|| i1.cmp(i2)))
}

/// Returns the start position (ms) of the next chapter strictly after `pos_ms`, if any.
pub fn next_chapter_ms(chapters: &[Chapter], pos_ms: f64) -> Option<f64> {
    if !pos_ms.is_finite() || chapters.is_empty() {
        return None;
    }
    chapters
        .iter()
        .filter(|ch| ch.start_ms.is_finite() && ch.start_ms > pos_ms)
        .map(|ch| ch.start_ms)
        .min_by(|a, b| a.total_cmp(b))
}

/// Returns the target position (ms) when stepping backward a chapter: if more than 3 seconds into
/// the current chapter, restarts the current chapter; otherwise jumps to the previous chapter.
pub fn prev_chapter_ms(chapters: &[Chapter], pos_ms: f64) -> Option<f64> {
    const RESTART_THRESHOLD_MS: f64 = 3_000.0;
    let (idx, cur) = current_chapter(chapters, pos_ms)?;
    if pos_ms - cur.start_ms > RESTART_THRESHOLD_MS {
        Some(cur.start_ms)
    } else if idx > 0 {
        chapters
            .iter()
            .filter(|ch| ch.start_ms.is_finite() && ch.start_ms < cur.start_ms)
            .map(|ch| ch.start_ms)
            .max_by(|a, b| a.total_cmp(b))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_chapters_sorts_fills_blank_names_and_drops_invalid() {
        let payload = json!({
            "Chapters": [
                { "Name": "Act II", "StartPositionTicks": 1_200_000_000i64 },
                { "Name": "Invalid negative", "StartPositionTicks": -50_000i64 },
                { "Name": "   ", "StartPositionTicks": 0i64 },
                { "Name": "Act I", "StartPositionTicks": 600_000_000i64 },
                { "Name": "Missing ticks" }
            ]
        });
        let chapters = parse_chapters_from_json(&payload);
        assert_eq!(
            chapters,
            vec![
                Chapter { name: "Chapter 1".to_owned(), start_ms: 0.0 },
                Chapter { name: "Act I".to_owned(), start_ms: 60_000.0 },
                Chapter { name: "Act II".to_owned(), start_ms: 120_000.0 },
            ]
        );
        assert!(parse_chapters_from_json(&json!({})).is_empty());
    }

    #[test]
    fn parse_trickplay_picks_width_closest_to_320() {
        let source_id = Uuid::parse_str("11111111-2222-3333-4444-555555555555").unwrap();
        let other_id = Uuid::parse_str("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee").unwrap();
        let payload = json!({
            "Trickplay": {
                "11111111222233334444555555555555": {
                    "160": { "Width": 160, "Height": 90, "TileWidth": 10, "TileHeight": 10, "Interval": 10000, "ThumbnailCount": 250 },
                    "320": { "Width": 320, "Height": 180, "TileWidth": 10, "TileHeight": 10, "Interval": 10000, "ThumbnailCount": 250 },
                    "640": { "Width": 640, "Height": 360, "TileWidth": 5, "TileHeight": 5, "Interval": 10000, "ThumbnailCount": 250 }
                }
            }
        });

        let info = parse_trickplay_from_json(&payload, source_id).unwrap();
        assert_eq!(
            info,
            TrickplayInfo {
                width: 320,
                height: 180,
                tile_width: 10,
                tile_height: 10,
                interval_ms: 10_000,
                thumbnail_count: 250,
            }
        );
        assert_eq!(parse_trickplay_from_json(&payload, other_id), None);

        // Closest to 320 when 320 itself is absent (240 vs 480 -> 240 is 80px away vs 160px).
        let payload_no_320 = json!({
            "Trickplay": {
                "11111111-2222-3333-4444-555555555555": {
                    "480": { "Width": 480, "Height": 270, "TileWidth": 5, "TileHeight": 5, "Interval": 10000, "ThumbnailCount": 50 },
                    "240": { "Width": 240, "Height": 135, "TileWidth": 10, "TileHeight": 10, "Interval": 10000, "ThumbnailCount": 50 }
                }
            }
        });
        assert_eq!(parse_trickplay_from_json(&payload_no_320, source_id).unwrap().width, 240);
    }

    #[test]
    fn trickplay_tile_math_and_url_generation() {
        let info = TrickplayInfo {
            width: 320,
            height: 180,
            tile_width: 10,
            tile_height: 10,
            interval_ms: 10_000,
            thumbnail_count: 250,
        };

        // Start of video -> tile 0, (0, 0)
        assert_eq!(
            trickplay_tile_for_position(&info, 0.0),
            Some(TrickplayTile { tile_index: 0, col: 0, row: 0, offset_x: 0, offset_y: 0, width: 320, height: 180 })
        );
        // 135 seconds -> thumb 13 -> tile 0, row 1, col 3 -> offset (960, 180)
        assert_eq!(
            trickplay_tile_for_position(&info, 135_000.0),
            Some(TrickplayTile { tile_index: 0, col: 3, row: 1, offset_x: 960, offset_y: 180, width: 320, height: 180 })
        );
        // 1,050 seconds -> thumb 105 -> tile 1, in_tile 5 -> row 0, col 5 -> offset (1600, 0)
        assert_eq!(
            trickplay_tile_for_position(&info, 1_050_000.0),
            Some(TrickplayTile { tile_index: 1, col: 5, row: 0, offset_x: 1600, offset_y: 0, width: 320, height: 180 })
        );
        // Beyond end -> clamps to thumb 249 -> tile 2, in_tile 49 -> row 4, col 9
        assert_eq!(
            trickplay_tile_for_position(&info, 99_999_000.0),
            Some(TrickplayTile { tile_index: 2, col: 9, row: 4, offset_x: 2880, offset_y: 720, width: 320, height: 180 })
        );
        // Negative clamps to 0; NaN returns None
        assert_eq!(trickplay_tile_for_position(&info, -500.0).unwrap().tile_index, 0);
        assert_eq!(trickplay_tile_for_position(&info, f64::NAN), None);

        let item_id = Uuid::parse_str("12345678-1234-1234-1234-123456789abc").unwrap();
        let source_id = Uuid::parse_str("abcdef01-2345-6789-abcd-ef0123456789").unwrap();
        let url = trickplay_tile_url("https://media.example/", item_id, 320, 2, source_id, Some("tok123")).unwrap();
        assert_eq!(
            url,
            "https://media.example/Videos/12345678-1234-1234-1234-123456789abc/Trickplay/320/2.jpg?mediaSourceId=abcdef0123456789abcdef0123456789&api_key=tok123"
        );
        // Special characters in token are query-encoded and invalid/non-HTTP bases return None.
        let encoded = trickplay_tile_url("https://media.example/jellyfin", item_id, 320, 0, source_id, Some("a&b=c+d/e")).unwrap();
        assert!(encoded.starts_with("https://media.example/jellyfin/Videos/"));
        assert!(encoded.ends_with("api_key=a%26b%3Dc%2Bd%2Fe"));
        assert_eq!(trickplay_tile_url("not a url", item_id, 320, 0, source_id, Some("tok")), None);
        assert_eq!(trickplay_tile_url("file:///tmp/x", item_id, 320, 0, source_id, Some("tok")), None);
    }

    #[test]
    fn checked_sheet_dimensions_rejects_overflow_zero_and_oversized() {
        let valid = TrickplayInfo {
            width: 320,
            height: 180,
            tile_width: 10,
            tile_height: 10,
            interval_ms: 10_000,
            thumbnail_count: 100,
        };
        assert_eq!(checked_sheet_dimensions(&valid), Some((3200, 1800)));

        let overflow_w = TrickplayInfo { width: u32::MAX, tile_width: 2, ..valid.clone() };
        assert_eq!(checked_sheet_dimensions(&overflow_w), None);

        let overflow_h = TrickplayInfo { height: u32::MAX, tile_height: 2, ..valid.clone() };
        assert_eq!(checked_sheet_dimensions(&overflow_h), None);

        let zero = TrickplayInfo { tile_width: 0, ..valid.clone() };
        assert_eq!(checked_sheet_dimensions(&zero), None);

        let oversized = TrickplayInfo { width: 1000, tile_width: 20, ..valid };
        assert_eq!(checked_sheet_dimensions(&oversized), None);
    }

    #[test]
    fn chapter_navigation_helpers_handle_boundaries() {
        let chapters = vec![
            Chapter { name: "Opening".to_owned(), start_ms: 0.0 },
            Chapter { name: "Part 1".to_owned(), start_ms: 60_000.0 },
            Chapter { name: "Part 2".to_owned(), start_ms: 180_000.0 },
        ];

        assert_eq!(current_chapter(&chapters, 0.0).map(|(i, c)| (i, c.name.as_str())), Some((0, "Opening")));
        assert_eq!(current_chapter(&chapters, 59_999.0).map(|(i, _)| i), Some(0));
        assert_eq!(current_chapter(&chapters, 60_000.0).map(|(i, _)| i), Some(1));
        assert_eq!(current_chapter(&chapters, 200_000.0).map(|(i, _)| i), Some(2));
        assert_eq!(current_chapter(&chapters, f64::NAN), None);

        assert_eq!(next_chapter_ms(&chapters, 0.0), Some(60_000.0));
        assert_eq!(next_chapter_ms(&chapters, 60_000.0), Some(180_000.0));
        assert_eq!(next_chapter_ms(&chapters, 180_000.0), None);
        assert_eq!(next_chapter_ms(&chapters, 200_000.0), None);

        // Within 3s of chapter start -> previous chapter (or None at chapter 0).
        assert_eq!(prev_chapter_ms(&chapters, 1_500.0), None);
        assert_eq!(prev_chapter_ms(&chapters, 61_500.0), Some(0.0));
        assert_eq!(prev_chapter_ms(&chapters, 182_000.0), Some(60_000.0));
        // Past 3s into chapter -> restart current chapter.
        assert_eq!(prev_chapter_ms(&chapters, 15_000.0), Some(0.0));
        assert_eq!(prev_chapter_ms(&chapters, 95_000.0), Some(60_000.0));
        assert_eq!(prev_chapter_ms(&chapters, 210_000.0), Some(180_000.0));
    }
}
