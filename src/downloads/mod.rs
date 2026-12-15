//! Films and episodes downloaded to the device, to watch without the server (issue #6): the file
//! as it is (the version the player would play), its text subtitles as WebVTT files, a picture,
//! and the item as the server described it, so that it shows and plays with no connection.
//!
//! On Android the file comes through Android's DownloadManager (`Downloads.java`, the native
//! component `remux.downloads`), which goes on while the app is closed and waits for Wi-Fi; the
//! rest the app fetches itself. What is downloaded is kept in NSH's storage (`remux_downloads`).
//! A download plays from the device also while online. Where it was left, when the server could
//! not be told (offline), is kept and told once it can be ([`sync`]).
//!
//! Not on a TV (little storage, always on the network) and not on the web, which has the server's
//! own Download instead (the item menu).

#[cfg(target_os = "android")]
pub mod android;
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
pub mod desktop;

use std::cell::Cell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};

use anyhow::{anyhow, Result};
use nsh_core::prelude::*;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::media::{ImageType, Media, MediaType};
use crate::player::engine::StreamKind;
use crate::player::stream::ResolvedStream;
use crate::sdks::{self, PlayMethod};
use crate::server::JellyfinServer;
use crate::session::store;
use crate::settings::DownloadQuality;

const KEY: &str = "remux_downloads";

/// How far a download is.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub enum State {
    /// Asked for; the DownloadManager has not started it yet.
    Queued,
    /// Waiting: for Wi-Fi, for a connection (why).
    Waiting(String),
    Running,
    Done,
    Failed(String),
}

/// One downloaded film or episode.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Download {
    /// The item's.
    pub id: Uuid,
    /// The account it was downloaded with: where it was left is told to that one.
    pub user_id: Uuid,
    /// The item as the server described it (`BaseItemDto`), which [`Download::media`] reads.
    pub item: serde_json::Value,
    /// What the player plays: the file and the subtitles on the device.
    pub stream: ResolvedStream,
    /// The folder of its files.
    pub folder: String,
    /// The picture of it on the device (a poster, an episode's still), if one came.
    pub picture: Option<String>,
    /// The DownloadManager's id of the file; -1 until it has one.
    pub job: i64,
    pub state: State,
    pub bytes: u64,
    pub total: u64,
    pub added_ms: f64,
    /// Where it was left (ms) while the server could not be told.
    pub unsent: Option<f64>,
}

static IN_FLIGHT: LazyLock<Mutex<HashSet<Uuid>>> = LazyLock::new(Default::default);

impl Download {
    /// The item, as the app has it.
    pub fn media(&self) -> Option<Media> {
        let item: sdks::BaseItemDto = serde_json::from_value(self.item.clone()).ok()?;
        Media::try_from(item).ok()
    }

    /// The video file.
    fn file(&self) -> String {
        Path::new(&self.folder).join("video").to_string_lossy().into_owned()
    }

    /// How far it is, in words: "1.2 GB", "42% of 1.2 GB", "Waiting for Wi-Fi".
    pub fn status(&self) -> String {
        match &self.state {
            State::Queued => "Waiting to start".into(),
            State::Waiting(why) => why.clone(),
            State::Running if self.total > 0 => {
                format!("{}% of {}", self.bytes * 100 / self.total, size(self.total))
            }
            State::Running => format!("{} so far", size(self.bytes)),
            State::Done => size(self.total.max(self.bytes)),
            State::Failed(why) => format!("Failed: {why}"),
        }
    }

    /// 0 to 1 while it is coming.
    pub fn fraction(&self) -> Option<f32> {
        matches!(self.state, State::Running | State::Waiting(_)).then(|| if self.total > 0 { self.bytes as f32 / self.total as f32 } else { 0.0 })
    }
}

/// "1.2 GB", "340 MB".
pub fn size(bytes: u64) -> String {
    let gb = bytes as f64 / 1e9;
    if gb >= 1.0 { format!("{gb:.1} GB") } else { format!("{:.0} MB", bytes as f64 / 1e6) }
}

/// Strictly builds a UUID-named item folder directly under `root` (zero path traversal).
pub fn safe_item_folder(root: &Path, id: Uuid) -> PathBuf {
    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
    {
        desktop::safe_item_folder(root, id)
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    {
        root.join(id.simple().to_string())
    }
}

/// Total local bytes occupied by completed downloads.
pub fn total_downloaded_bytes(items: &[Download]) -> u64 {
    items
        .iter()
        .filter(|download| download.state == State::Done)
        .map(|download| download.total.max(download.bytes))
        .fold(0u64, u64::saturating_add)
}

/// Selects up to `count` unwatched episodes strictly after `current_id` that are not already
/// downloaded (or in progress).
pub fn select_smart_next_episodes(
    episodes: &[Media],
    current_id: Uuid,
    count: usize,
    already_downloaded: &HashSet<Uuid>,
) -> Vec<Media> {
    if count == 0 {
        return Vec::new();
    }
    let Some(pos) = episodes.iter().position(|ep| ep.id == current_id) else {
        return Vec::new();
    };
    episodes[pos + 1..]
        .iter()
        .filter(|ep| !ep.is_watched() && !already_downloaded.contains(&ep.id))
        .take(count)
        .cloned()
        .collect()
}

fn file_url(path: &Path) -> String {
    #[cfg(not(target_arch = "wasm32"))]
    if let Ok(url) = url::Url::from_file_path(path) {
        return url.to_string();
    }
    format!("file://{}", path.to_string_lossy().replace('\\', "/"))
}

const DOWNLOAD_AUDIO_BITRATE_BPS: i32 = 192_000;

fn build_download_stream_url(
    base: &url::Url,
    token: &str,
    item_id: Uuid,
    source_id: Uuid,
    quality: DownloadQuality,
) -> url::Url {
    match (quality.max_bitrate_bps(), quality.max_height()) {
        (None, None) => sdks::video_stream_url(
            base,
            item_id,
            &sdks::VideoStreamQuery {
                static_: Some(true),
                media_source_id: Some(source_id),
                ..Default::default()
            },
            Some(token),
        ),
        (bitrate, height) => {
            let mut url = base
                .join(&format!("Videos/{}/stream", item_id.simple()))
                .unwrap_or_else(|_| base.clone());
            url.set_query(None);
            {
                let mut pairs = url.query_pairs_mut();
                pairs
                    .append_pair("static", "false")
                    .append_pair("mediaSourceId", &source_id.simple().to_string())
                    .append_pair("videoCodec", "h264")
                    .append_pair("audioCodec", "aac")
                    .append_pair("container", "mp4")
                    .append_pair("AudioBitRate", &DOWNLOAD_AUDIO_BITRATE_BPS.to_string());
                if let Some(total_bps) = bitrate {
                    let video_bps = total_bps.saturating_sub(DOWNLOAD_AUDIO_BITRATE_BPS).max(500_000);
                    pairs.append_pair("VideoBitRate", &video_bps.to_string());
                }
                if let Some(h) = height {
                    pairs.append_pair("MaxHeight", &h.to_string());
                }
                pairs.append_pair("api_key", token);
            }
            url
        }
    }
}

fn download_stream_url(
    server: &JellyfinServer,
    item_id: Uuid,
    source_id: Uuid,
    quality: DownloadQuality,
) -> url::Url {
    let base = url::Url::parse(&format!("{}/", server.address().trim_end_matches('/')))
        .unwrap_or_else(|_| server.direct_stream_url(item_id, source_id));
    build_download_stream_url(&base, server.token(), item_id, source_id, quality)
}

fn fetch_with_origin_headers(raw_url: &str) -> nsh_core::platform::HttpRequest {
    let mut request = nsh_core::platform::HttpRequest::new("GET", raw_url);
    if let Ok(parsed) = url::Url::parse(raw_url) {
        let cfg = untracked(crate::settings::settings);
        for (name, value) in crate::sdks::headers_for_origin(
            &parsed,
            cfg.custom_headers_origin.as_deref(),
            &cfg.custom_headers,
        ) {
            request = request.header(name, value);
        }
    }
    request
}

#[derive(Clone, Default, PartialEq)]
struct List(Vec<Download>);

thread_local! {
    static LOADED: Cell<bool> = const { Cell::new(false) };
}

static SYNCING: AtomicBool = AtomicBool::new(false);

struct SyncGuard;

impl Drop for SyncGuard {
    fn drop(&mut self) {
        SYNCING.store(false, Ordering::Release);
    }
}

/// The folder downloads go to, which Android names (`Downloads.dir`); unset elsewhere.
static DIR: OnceLock<String> = OnceLock::new();

/// Set by the Android component as it starts.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub fn set_dir(dir: String) {
    if !dir.is_empty() {
        let _ = DIR.set(dir);
    }
}

/// Whether this device supports local offline downloads (Android phone/tablet and desktop, not TV/web).
pub fn available() -> bool {
    cfg!(any(
        target_os = "android",
        target_os = "windows",
        target_os = "linux",
        target_os = "macos"
    )) && !crate::ui::tokens::is_tv()
}

fn download_root() -> Result<PathBuf> {
    if let Some(dir) = DIR.get() {
        return Ok(PathBuf::from(dir));
    }
    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
    {
        let dir = DIR.get_or_init(|| desktop::downloads_root_dir().to_string_lossy().into_owned());
        return Ok(PathBuf::from(dir));
    }
    #[allow(unreachable_code)]
    Err(anyhow!("this device has no storage for downloads"))
}

/// The list, read from storage the first time.
fn list() -> Signal<List> {
    let list = global::<List>();
    if !LOADED.with(|loaded| loaded.replace(true)) {
        let kept: Vec<Download> = store::get(KEY).and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default();
        list.set(List(kept));
    }
    list
}

fn save(downloads: &[Download]) {
    match serde_json::to_string(downloads) {
        Ok(text) => store::set(KEY, &text),
        Err(error) => log::error!("could not keep the downloads: {error}"),
    }
}

/// Changes the list, and keeps it.
fn change(f: impl FnOnce(&mut Vec<Download>)) {
    let list = list();
    let mut downloads = list.with_untracked(|list| list.0.clone());
    f(&mut downloads);
    save(&downloads);
    list.set(List(downloads));
}

/// Every download, the newest first (tracked).
pub fn all() -> Vec<Download> {
    let mut downloads = list().with(|list| list.0.clone());
    downloads.sort_by(|a, b| b.added_ms.total_cmp(&a.added_ms));
    downloads
}

/// Whether anything is downloaded (or coming), untracked: for the offline start.
pub fn any() -> bool {
    list().with_untracked(|list| !list.0.is_empty())
}

/// The download of `id`, if there is one (tracked).
pub fn of(id: Uuid) -> Option<Download> {
    list().with(|list| list.0.iter().find(|download| download.id == id).cloned())
}

/// What to play for `id` when it is downloaded and its file is there: the item and the stream
/// from the device.
pub fn playable(id: Uuid) -> Option<(Media, ResolvedStream)> {
    let download = list().with_untracked(|list| list.0.iter().find(|download| download.id == id && download.state == State::Done).cloned())?;
    if !std::path::Path::new(&download.file()).exists() {
        log::warn!("download {id}: its file is gone");
        return None;
    }
    Some((download.media()?, download.stream))
}

/// The element the Android commands go to (the shell's `remux.downloads`).
#[cfg(target_os = "android")]
#[derive(Clone, Copy, Default)]
struct Host(Option<ElementRef>);

#[cfg(target_os = "android")]
pub fn attach(host: ElementRef) {
    global::<Host>().set(Host(Some(host)));
}

#[cfg(target_os = "android")]
fn command(name: &str, args: serde_json::Value) {
    match global::<Host>().get_untracked() {
        Host(Some(host)) => host.command(name, args),
        Host(None) => log::warn!("downloads: no host for {name}"),
    }
}

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
static DESKTOP_RECONCILED: AtomicBool = AtomicBool::new(false);

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
fn reconcile_interrupted_desktop_downloads() {
    if DESKTOP_RECONCILED.swap(true, Ordering::AcqRel) {
        return;
    }
    desktop::cleanup_orphaned_part_files(&desktop::downloads_root_dir());
    let has_stale = list().with_untracked(|list| {
        list.0.iter().any(|dl| {
            matches!(dl.state, State::Queued | State::Running | State::Waiting(_))
        })
    });
    if has_stale {
        change(|downloads| {
            for dl in downloads.iter_mut() {
                if matches!(dl.state, State::Queued | State::Running | State::Waiting(_)) {
                    dl.state = State::Failed("Interrupted when Remux closed".into());
                }
            }
        });
    }
}

/// The download host mounted once in the shell (and offline screen): Android's DownloadManager
/// component on Android, or the desktop progress event drainer on Windows/macOS/Linux.
pub fn host() -> AnyElement {
    #[cfg(target_os = "android")]
    {
        if !available() {
            return view().into_element();
        }
        let host = element_ref();
        attach(host);
        native(android::NAME)
            .element_ref(&host)
            .absolute()
            .size(px(1.0))
            .on_native_event(|event: &NativeEvent| match &*event.name {
                "state" => on_state(&event.data),
                "enqueued" => {
                    let item = event.data.get("item").and_then(serde_json::Value::as_str).and_then(|id| id.parse().ok());
                    let job = event.data.get("job").and_then(serde_json::Value::as_i64).unwrap_or(-1);
                    if let Some(item) = item {
                        on_enqueued(item, job);
                    }
                }
                _ => {}
            })
            .into_element()
    }
    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
    {
        if available() {
            reconcile_interrupted_desktop_downloads();
            let owner = Owner::current();
            spawn(async move {
                loop {
                    timer(std::time::Duration::from_millis(250)).await;
                    if !owner.is_live() {
                        break;
                    }
                    let events = desktop::drain_events();
                    if !events.is_empty() {
                        owner.run(|| {
                            for ev in events {
                                on_desktop_progress(ev.item_id, ev.job_id, ev.progress);
                            }
                        });
                    }
                }
            });
        }
        view().into_element()
    }
    #[cfg(not(any(target_os = "android", target_os = "windows", target_os = "linux", target_os = "macos")))]
    {
        view().into_element()
    }
}

/// Guard keeping an item marked as in-flight while `start()` is running.
struct InFlightGuard(Uuid);

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        IN_FLIGHT.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&self.0);
    }
}

fn try_begin_download(id: Uuid) -> Option<InFlightGuard> {
    let mut in_flight = IN_FLIGHT.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if in_flight.insert(id) { Some(InFlightGuard(id)) } else { None }
}

#[cfg(test)]
pub(crate) fn set_for_test(downloads: Vec<Download>) {
    list().set(List(downloads));
}

/// Downloads `version` of `media` (a film or an episode; else the server's first version): its
/// file, subtitles and picture. Errs when it
/// can't be started (the server, the storage); how the file comes shows on [`of`].
pub async fn start(server: Arc<JellyfinServer>, media: Media, version: Option<Uuid>) -> Result<()> {
    if untracked(|| of(media.id)).is_some_and(|download| !matches!(download.state, State::Failed(_))) {
        return Ok(());
    }
    let Some(_in_flight) = try_begin_download(media.id) else {
        return Ok(());
    };
    let root = download_root()?;
    let item = server.item_dto(media.id).await?.ok_or_else(|| anyhow!("the server does not know it"))?;
    let full = Media::try_from(item.clone())?;
    // The version chosen, else the server's first.
    let source = version
        .and_then(|version| full.media_sources.iter().find(|source| source.id == version))
        .or_else(|| full.media_sources.first())
        .cloned()
        .ok_or_else(|| anyhow!("it has no file"))?;
    // How it plays here: its tracks, the subtitles the server makes as WebVTT, the segments.
    let capabilities = crate::capabilities::Capabilities::detect();
    let resolved = crate::player::stream::resolve(&server, &full, Some(&source), &capabilities, None, None, false).await?;

    let folder_path = safe_item_folder(&root, media.id);
    let folder = folder_path.to_string_lossy().into_owned();
    // What a failed one left: drop any old download job before deleting its folder.
    if let Some(old_job) = untracked(|| of(media.id))
        .filter(|download| matches!(download.state, State::Failed(_)) && download.job >= 0)
        .map(|download| download.job)
    {
        #[cfg(target_os = "android")]
        command("remove", serde_json::json!({ "job": old_job }));
        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
        desktop::cancel_job(old_job);
        #[cfg(not(any(target_os = "android", target_os = "windows", target_os = "linux", target_os = "macos")))]
        let _ = old_job;
    }
    let _ = std::fs::remove_dir_all(&folder_path);
    std::fs::create_dir_all(&folder_path)?;

    // The subtitles the server makes, as files; one that does not come is left out. A picture
    // one the server would draw into the video can't be had of the file.
    let mut subtitle_tracks = Vec::new();
    for mut track in resolved.subtitle_tracks.clone() {
        if track.burned {
            continue;
        }
        if !track.url.is_empty() {
            let path = folder_path.join(format!("subtitle-{}.vtt", track.index));
            match fetch(fetch_with_origin_headers(track.url.as_str())).await {
                Ok(response) if response.ok() && std::fs::write(&path, &response.body).is_ok() => track.url = file_url(&path),
                Ok(response) => {
                    log::warn!("download {}: subtitle {}: HTTP {}", media.id, track.index, response.status());
                    continue;
                }
                Err(error) => {
                    log::warn!("download {}: subtitle {}: {error}", media.id, track.index);
                    continue;
                }
            }
        }
        subtitle_tracks.push(track);
    }

    // A picture for the list: an episode's still, else the poster.
    let picture_url = if full.media_type == MediaType::Episode { server.still_url(&full, 480) } else { server.image_url_at(&full, ImageType::Poster, 300) };
    let mut picture = None;
    if let Some(url) = picture_url {
        let path = folder_path.join("picture.jpg");
        if let Ok(response) = fetch(fetch_with_origin_headers(url.as_str())).await {
            if response.ok() && std::fs::write(&path, &response.body).is_ok() {
                picture = Some(file_url(&path));
            }
        }
    }

    let video_path = folder_path.join("video");
    let dolby_vision = source.media_streams.iter().any(|stream| stream.type_ == crate::media::MediaStreamType::Video && stream.dv_profile.is_some());
    let audio = resolved.audio_tracks.first().map(|track| track.index);
    let stream = ResolvedStream {
        url: file_url(&video_path),
        kind: StreamKind::Direct,
        method: PlayMethod::DirectPlay,
        play_session_id: None,
        subtitle: resolved.subtitle.filter(|index| subtitle_tracks.iter().any(|track| track.index == *index)),
        subtitle_tracks,
        // The file starts with its own default track.
        audio: if resolved.method == PlayMethod::DirectPlay { resolved.audio } else { audio },
        dolby_vision,
        source_id: source.id,
        ..resolved
    };

    let current_settings = untracked(crate::settings::settings);
    let target_url = download_stream_url(&server, media.id, source.id, current_settings.download_quality);

    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
    let job_id = {
        let headers = crate::sdks::headers_for_origin(
            &target_url,
            current_settings.custom_headers_origin.as_deref(),
            &current_settings.custom_headers,
        );
        desktop::enqueue_item_job(media.id, target_url.to_string(), video_path.clone(), headers)
    };
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    let job_id = -1i64;

    let download = Download {
        id: media.id,
        user_id: server.user_id(),
        item: serde_json::to_value(&item)?,
        stream,
        folder,
        picture,
        job: job_id,
        state: State::Queued,
        bytes: 0,
        total: 0,
        added_ms: nsh_core::time::unix_ms() as f64,
        unsent: None,
    };
    change(|downloads| {
        downloads.retain(|other| other.id != media.id);
        downloads.push(download);
    });

    #[cfg(target_os = "android")]
    {
        let description = match (&full.series_name, full.season_number, full.index_number) {
            (Some(show), Some(season), Some(episode)) => format!("{show} · S{season}E{episode}"),
            _ => "Remux".into(),
        };
        command(
            "enqueue",
            serde_json::json!({
                "item": media.id.to_string(),
                "url": target_url.to_string(),
                "path": video_path.to_string_lossy().into_owned(),
                "title": full.title,
                "description": description,
                "wifiOnly": !current_settings.downloads_on_mobile_data,
            }),
        );
    }
    #[cfg(not(target_os = "android"))]
    let _ = (&target_url, &video_path);

    Ok(())
}

/// Downloads every episode of `season` that is not downloaded yet: how many it started.
pub async fn start_season(server: Arc<JellyfinServer>, season: Uuid) -> Result<usize> {
    let query = crate::server::MediaQuery::builder().parent(season).types(vec![MediaType::Episode]).limit(500).build();
    let episodes = server.media(&query).await?;
    start_season_episodes(episodes, |episode| {
        let server = server.clone();
        async move { start(server, episode, None).await }
    })
    .await
}

async fn start_season_episodes<F, Fut>(episodes: Vec<Media>, mut starter: F) -> Result<usize>
where
    F: FnMut(Media) -> Fut,
    Fut: std::future::Future<Output = Result<()>>,
{
    let mut started = 0;
    for episode in episodes {
        if untracked(|| of(episode.id)).is_none_or(|download| matches!(download.state, State::Failed(_))) {
            let id = episode.id;
            match starter(episode).await {
                Ok(()) => started += 1,
                Err(error) => log::warn!("download season: episode {id} failed: {error}"),
            }
        }
    }
    Ok(started)
}

/// The DownloadManager took the file of `item` as `job` (-1: it refused).
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub fn on_enqueued(item: Uuid, job: i64) {
    change(|downloads| {
        if let Some(download) = downloads.iter_mut().find(|download| download.id == item) {
            download.job = job;
            if job < 0 {
                download.state = State::Failed("Android did not take the download".into());
            }
        }
    });
}

/// How far the DownloadManager's downloads are (`Downloads.snapshot`).
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub fn on_state(data: &serde_json::Value) {
    let Some(jobs) = data.as_array() else { return };
    let list = list();
    let downloads = list.with_untracked(|list| list.0.clone());
    let mut changed = false;
    let mut state_changed = false;
    let mut next = downloads.clone();
    for download in next.iter_mut().filter(|download| download.job >= 0) {
        let job = jobs.iter().find(|job| job.get("id").and_then(serde_json::Value::as_i64) == Some(download.job));
        let (state, bytes, total) = match job {
            Some(job) => {
                let text = |key: &str| job.get(key).and_then(serde_json::Value::as_str).unwrap_or_default().to_owned();
                let number = |key: &str| job.get(key).and_then(serde_json::Value::as_i64).unwrap_or(0).max(0) as u64;
                let state = match text("state").as_str() {
                    "queued" => State::Queued,
                    "waiting" => State::Waiting(text("reason")),
                    "running" => State::Running,
                    "done" => State::Done,
                    _ => State::Failed(text("reason")),
                };
                (state, number("bytes"), number("total"))
            }
            // Gone from Android's list (cancelled from its notification) before it finished.
            None if download.state != State::Done => (State::Failed("It was stopped".into()), download.bytes, download.total),
            None => continue,
        };
        if state != download.state {
            state_changed = true;
        }
        if state != download.state || bytes != download.bytes || total != download.total {
            changed = true;
            download.state = state;
            download.bytes = bytes;
            download.total = total;
        }
    }
    if changed {
        // Kept when a state changes, not for every byte.
        if state_changed {
            save(&next);
        }
        list.set(List(next));
    }
}

/// Applies a progress update from the desktop streaming downloader on the UI thread.
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
pub fn on_desktop_progress(item_id: Uuid, job_id: i64, progress: desktop::DesktopProgress) {
    let list = list();
    let mut next = list.with_untracked(|list| list.0.clone());
    let Some(download) = next.iter_mut().find(|dl| dl.id == item_id && dl.job == job_id) else {
        return;
    };
    let (new_state, new_bytes, new_total) = match progress {
        desktop::DesktopProgress::Running { bytes, total } => (State::Running, bytes, total),
        desktop::DesktopProgress::Done { bytes, total } => (State::Done, bytes, total.max(bytes)),
        desktop::DesktopProgress::Failed { reason } => (State::Failed(reason), download.bytes, download.total),
        desktop::DesktopProgress::Cancelled => return,
    };
    let state_changed = download.state != new_state;
    if state_changed || download.bytes != new_bytes || download.total != new_total {
        download.state = new_state;
        download.bytes = new_bytes;
        download.total = new_total;
        if state_changed {
            save(&next);
        }
        list.set(List(next));
    }
}

/// Takes the download of `id` away: the file stops coming, and its files go.
pub fn remove(id: Uuid) {
    let Some(download) = untracked(|| of(id)) else { return };
    if download.job >= 0 {
        #[cfg(target_os = "android")]
        command("remove", serde_json::json!({ "job": download.job }));
        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
        desktop::cancel_job(download.job);
    }
    if let Err(error) = std::fs::remove_dir_all(&download.folder) {
        log::warn!("download {id}: could not delete its files: {error}");
    }
    change(|downloads| downloads.retain(|other| other.id != id));
}

/// Removes a completed local download owned by `owner_user_id` when `auto_delete_watched_downloads`
/// is enabled. Never deletes another account's download.
pub fn cleanup_watched_download(item_id: Uuid, owner_user_id: Uuid) {
    if !untracked(crate::settings::settings).auto_delete_watched_downloads {
        return;
    }
    if untracked(|| of(item_id))
        .is_some_and(|dl| dl.user_id == owner_user_id && dl.state == State::Done)
    {
        log::info!("smart downloads: auto-deleting watched download {item_id}");
        remove(item_id);
    }
}

/// Automatically downloads up to `smart_download_next_episodes` upcoming unwatched episodes after
/// finishing `finished_episode`.
pub async fn trigger_smart_downloads(server: Arc<JellyfinServer>, finished_episode: Media) {
    if !available() || finished_episode.media_type != MediaType::Episode {
        return;
    }
    let count = untracked(crate::settings::settings).smart_download_next_episodes as usize;
    if count == 0 {
        return;
    }
    let Some(series_id) = finished_episode.series_id else {
        return;
    };
    if !server.can_download().await {
        return;
    }
    let Ok(res) = server
        .api()
        .execute(sdks::GetEpisodes {
            series_id,
            query: sdks::GetItemsQuery {
                user_id: Some(server.user_id()),
                start_item_id: Some(finished_episode.id),
                limit: Some((count as u32).saturating_mul(3).max(10)),
                fields: Some(vec![sdks::ItemFields::MediaSources]),
                ..Default::default()
            },
        })
        .await
    else {
        return;
    };
    let episodes: Vec<Media> = res.items.into_iter().filter_map(|dto| Media::try_from(dto).ok()).collect();
    let already_downloaded: HashSet<Uuid> = untracked(all)
        .into_iter()
        .filter(|dl| !matches!(dl.state, State::Failed(_)))
        .map(|dl| dl.id)
        .collect();
    let targets = select_smart_next_episodes(&episodes, finished_episode.id, count, &already_downloaded);
    for ep in targets {
        let ep_id = ep.id;
        if let Err(err) = start(server.clone(), ep, None).await {
            log::warn!("smart downloads: could not start episode {ep_id}: {err}");
        }
    }
}

/// Whether any download has offline progress waiting to be told to the server.
pub fn has_unsent() -> bool {
    list().with_untracked(|list| list.0.iter().any(|download| download.unsent.is_some()))
}

/// Records final stop progress unconditionally, ignoring the sub-second throttle.
pub fn unsent_final(id: Uuid, position_ms: f64) {
    record_unsent(id, position_ms, true);
}

/// The server could not be told where `id` was left (offline): kept, for [`sync`]. Nothing for
/// what is not downloaded.
pub fn unsent(id: Uuid, position_ms: f64) {
    record_unsent(id, position_ms, false);
}

fn record_unsent(id: Uuid, position_ms: f64, force: bool) {
    let should_save = list().with_untracked(|list| {
        list.0.iter().find(|download| download.id == id).is_some_and(|download| {
            force || !download.unsent.is_some_and(|prev| (prev - position_ms).abs() < 1000.0)
        })
    });
    if should_save {
        change(|downloads| {
            if let Some(download) = downloads.iter_mut().find(|download| download.id == id) {
                download.unsent = Some(position_ms);
            }
        });
    }
}

/// The server was told where `id` was left: nothing is kept for it any more.
pub fn sent(id: Uuid) {
    if list().with_untracked(|list| list.0.iter().any(|download| download.id == id && download.unsent.is_some())) {
        change(|downloads| {
            if let Some(download) = downloads.iter_mut().find(|download| download.id == id) {
                download.unsent = None;
            }
        });
    }
}

/// Tells `server` where the downloads of its user were left while it could not be told: as a
/// playback that started and stopped there, which sets the position and whether it is watched.
pub async fn sync(server: Arc<JellyfinServer>) {
    if SYNCING.swap(true, Ordering::AcqRel) {
        return;
    }
    let _sync_guard = SyncGuard;
    let unsent: Vec<(Uuid, Uuid, f64)> = list().with_untracked(|list| {
        list.0
            .iter()
            .filter(|download| download.user_id == server.user_id())
            .filter_map(|download| download.unsent.map(|at| (download.id, download.stream.source_id, at)))
            .collect()
    });
    for (id, source, at) in unsent {
        let info = sdks::PlaybackInfo {
            item_id: id,
            media_source_id: Some(source.simple().to_string()),
            position_ticks: Some((at * 10_000.0) as i64),
            can_seek: true,
            play_method: Some(PlayMethod::DirectPlay),
            ..Default::default()
        };
        let api = server.api();
        let told = match api.execute(sdks::ReportPlaybackStart(info.clone())).await {
            Ok(_) => api.execute(sdks::ReportPlaybackStopped(info)).await.is_ok(),
            Err(_) => false,
        };
        if told {
            log::info!("download {id}: told the server where it was left offline");
            sent(id);
            crate::user_data::changed([Some(id)]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_size_reads_in_gigabytes_from_one_on() {
        assert_eq!(size(1_234_000_000), "1.2 GB");
        assert_eq!(size(340_000_000), "340 MB");
    }

    fn dummy_download(id: Uuid, state: State) -> Download {
        Download {
            id,
            user_id: Uuid::new_v4(),
            item: serde_json::json!({}),
            stream: ResolvedStream {
                item_id: id,
                source_id: Uuid::new_v4(),
                url: "file:///tmp/video".into(),
                kind: StreamKind::Direct,
                method: PlayMethod::DirectPlay,
                play_session_id: None,
                duration_ms: 0.0,
                audio: None,
                subtitle: None,
                audio_tracks: vec![],
                subtitle_tracks: vec![],
                segments: vec![],
                dolby_vision: false,
                container: None,
                transcoding_reasons: vec![],
                video_summary: None,
                audio_summary: None,
                bitrate: None,
                size: None,
            },
            folder: "/tmp/nonexistent-dl-test".into(),
            picture: None,
            job: 5,
            state,
            bytes: 0,
            total: 0,
            added_ms: 1.0,
            unsent: None,
        }
    }

    #[test]
    fn in_flight_guard_prevents_concurrent_double_tap() {
        let id = Uuid::new_v4();
        let first = try_begin_download(id);
        assert!(first.is_some(), "first acquisition should succeed");
        let second = try_begin_download(id);
        assert!(second.is_none(), "concurrent second acquisition should be rejected");
        drop(first);
        let third = try_begin_download(id);
        assert!(third.is_some(), "acquisition after drop should succeed");
    }

    #[test]
    fn start_season_continues_on_single_episode_error_and_retries_failed() {
        use nsh_core::platform::{Idiom, Os};
        use nsh_core::prelude::{IntoElement, component, text};
        use nsh_engine::EngineConfig;
        use nsh_testing::{Headless, windowed_root};

        fn ep(id: Uuid, name: &str) -> Media {
            let dto: sdks::BaseItemDto = serde_json::from_value(serde_json::json!({
                "Id": id,
                "Name": name,
                "Type": "Episode",
                "ParentIndexNumber": 1,
                "IndexNumber": 1
            }))
            .unwrap();
            Media::try_from(dto).unwrap()
        }

        #[component]
        fn Dummy() -> impl IntoElement {
            let ep1 = Uuid::new_v4();
            let ep2 = Uuid::new_v4();
            let ep3 = Uuid::new_v4();
            super::list().set(List(vec![dummy_download(ep3, State::Failed("network".into()))]));
            let episodes = vec![ep(ep1, "Ep 1"), ep(ep2, "Ep 2"), ep(ep3, "Ep 3")];
            let result = futures::executor::block_on(start_season_episodes(episodes, move |episode| async move {
                if episode.id == ep1 {
                    Err(anyhow!("transient failure"))
                } else {
                    Ok(())
                }
            }));
            text(if matches!(result, Ok(2)) { "season-ok" } else { "season-fail" })
        }

        let mut cfg = EngineConfig::new(windowed_root::<Dummy>());
        cfg.environment.os = Os::Web;
        cfg.environment.idiom = Idiom::Desktop;
        let mut app = Headless::start(cfg).unwrap();
        assert!(app.wait_for("season-ok").is_ok());
    }

    #[test]
    fn unsent_throttles_sub_second_updates() {
        use nsh_core::platform::{Idiom, Os};
        use nsh_core::prelude::{IntoElement, component, text};
        use nsh_engine::EngineConfig;
        use nsh_testing::{Headless, windowed_root};

        #[component]
        fn Dummy() -> impl IntoElement {
            let id = Uuid::new_v4();
            let mut dl = dummy_download(id, State::Done);
            dl.unsent = Some(10_000.0);
            super::list().set(List(vec![dl]));
            unsent(id, 10_500.0);
            let after_small = of(id).unwrap().unsent;
            unsent(id, 11_200.0);
            let after_large = of(id).unwrap().unsent;
            unsent_final(id, 11_450.0);
            let after_final = of(id).unwrap().unsent;
            let ok = after_small == Some(10_000.0) && after_large == Some(11_200.0) && after_final == Some(11_450.0);
            text(if ok { "throttled-ok" } else { "throttled-fail" })
        }

        let mut cfg = EngineConfig::new(windowed_root::<Dummy>());
        cfg.environment.os = Os::Web;
        cfg.environment.idiom = Idiom::Desktop;
        let mut app = Headless::start(cfg).unwrap();
        assert!(app.wait_for("throttled-ok").is_ok());
    }

    #[test]
    fn total_downloaded_bytes_counts_only_completed_items() {
        let mut done_a = dummy_download(Uuid::new_v4(), State::Done);
        done_a.bytes = 1_500_000_000;
        done_a.total = 1_500_000_000;

        let mut done_b = dummy_download(Uuid::new_v4(), State::Done);
        done_b.bytes = 2_000_000_000;
        done_b.total = 0; // total unknown -> falls back to bytes

        let mut running = dummy_download(Uuid::new_v4(), State::Running);
        running.bytes = 500_000_000;
        running.total = 3_000_000_000;

        let mut failed = dummy_download(Uuid::new_v4(), State::Failed("err".into()));
        failed.bytes = 999_000_000;
        failed.total = 999_000_000;

        assert_eq!(total_downloaded_bytes(&[done_a, done_b, running, failed]), 3_500_000_000);
        assert_eq!(total_downloaded_bytes(&[]), 0);
    }

    #[test]
    fn select_smart_next_episodes_picks_unwatched_not_downloaded_after_current() {
        fn make_ep(id: Uuid, index: u32, played: bool) -> Media {
            let dto: sdks::BaseItemDto = serde_json::from_value(serde_json::json!({
                "Id": id,
                "Name": format!("Episode {index}"),
                "Type": "Episode",
                "ParentIndexNumber": 1,
                "IndexNumber": index,
                "UserData": { "Played": played }
            }))
            .unwrap();
            Media::try_from(dto).unwrap()
        }

        let e1 = Uuid::new_v4();
        let e2 = Uuid::new_v4();
        let e3 = Uuid::new_v4();
        let e4 = Uuid::new_v4();
        let e5 = Uuid::new_v4();
        let e6 = Uuid::new_v4();
        let episodes = vec![
            make_ep(e1, 1, false), // before current -> ignored
            make_ep(e2, 2, true),  // current
            make_ep(e3, 3, true),  // watched -> skipped
            make_ep(e4, 4, false), // already downloaded -> skipped
            make_ep(e5, 5, false), // picked #1
            make_ep(e6, 6, false), // picked #2
        ];
        let mut existing = HashSet::new();
        existing.insert(e4);

        let picked = select_smart_next_episodes(&episodes, e2, 2, &existing);
        let picked_ids: Vec<Uuid> = picked.into_iter().map(|m| m.id).collect();
        assert_eq!(picked_ids, vec![e5, e6]);

        // count == 0 or unknown current_id -> empty
        assert!(select_smart_next_episodes(&episodes, e2, 0, &existing).is_empty());
        assert!(select_smart_next_episodes(&episodes, Uuid::new_v4(), 3, &existing).is_empty());
    }

    #[test]
    fn safe_item_folder_uses_strict_uuid_subdirectory() {
        let root = Path::new("/tmp/remux-downloads");
        let id = Uuid::parse_str("12345678-1234-5678-9abc-def012345678").unwrap();
        let folder = safe_item_folder(root, id);
        assert_eq!(folder.parent(), Some(root));
        assert_eq!(
            folder.file_name().and_then(|s| s.to_str()),
            Some("12345678123456789abcdef012345678")
        );
    }

    #[test]
    fn download_stream_url_uses_video_bitrate_audio_bitrate_and_max_height_for_presets() {
        let base = url::Url::parse("https://media.example/").unwrap();
        let item_id = Uuid::new_v4();
        let source_id = Uuid::new_v4();

        // Original uses direct stream (`Static=true`).
        let orig = build_download_stream_url(&base, "tok-abc", item_id, source_id, DownloadQuality::Original);
        let orig_pairs: std::collections::HashMap<_, _> = orig.query_pairs().into_owned().collect();
        assert_eq!(orig_pairs.get("Static").map(String::as_str), Some("true"));

        // Non-original uses VideoBitRate + AudioBitRate=192000 + MaxHeight (not maxStreamingBitrate).
        let hd720 = build_download_stream_url(&base, "tok-abc", item_id, source_id, DownloadQuality::Hd720);
        let q: std::collections::HashMap<_, _> = hd720.query_pairs().into_owned().collect();
        assert_eq!(q.get("static").map(String::as_str), Some("false"));
        assert_eq!(q.get("VideoBitRate").map(String::as_str), Some("5808000"));
        assert_eq!(q.get("AudioBitRate").map(String::as_str), Some("192000"));
        assert_eq!(q.get("MaxHeight").map(String::as_str), Some("720"));
        assert!(!q.contains_key("maxStreamingBitrate"));
    }

    #[test]
    fn cleanup_watched_download_is_strictly_owner_scoped() {
        use nsh_core::platform::{Idiom, Os};
        use nsh_core::prelude::{IntoElement, component, text};
        use nsh_engine::EngineConfig;
        use nsh_testing::{Headless, windowed_root};

        #[component]
        fn Dummy() -> impl IntoElement {
            let item_id = Uuid::new_v4();
            let user_a = Uuid::new_v4();
            let user_b = Uuid::new_v4();
            let mut dl = dummy_download(item_id, State::Done);
            dl.user_id = user_a;
            super::list().set(List(vec![dl]));

            crate::settings::update(|s| s.auto_delete_watched_downloads = true);

            // User B finishing the title must NOT delete User A's download.
            cleanup_watched_download(item_id, user_b);
            let kept_for_user_a = of(item_id).is_some();

            // User A finishing the title DOES delete User A's completed download.
            cleanup_watched_download(item_id, user_a);
            let removed_for_owner = of(item_id).is_none();

            crate::settings::update(|s| s.auto_delete_watched_downloads = false);

            text(if kept_for_user_a && removed_for_owner { "owner-ok" } else { "owner-fail" })
        }

        let mut cfg = EngineConfig::new(windowed_root::<Dummy>());
        cfg.environment.os = Os::Web;
        cfg.environment.idiom = Idiom::Desktop;
        let mut app = Headless::start(cfg).unwrap();
        assert!(app.wait_for("owner-ok").is_ok());
    }
}
