//! Cross-platform desktop streaming HTTP downloader (Windows, macOS, Linux).
//!
//! Streams files in constant O(64 KB) memory to a job-specific staging file
//! `<dest>.<job_id>.part`, checks cancellation on every chunk, enforces origin-scoped header &
//! query-credential hygiene across redirects (blocking HTTPS -> HTTP downgrades, userinfo in
//! redirect URLs, and cross-origin credential leaks), uses per-read socket timeouts (never capping
//! total multi-GB download duration), cleans up `.part` files via RAII on error/cancel/unwind, and
//! safely replaces `<dest>` only on complete `200 OK` writes.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use std::time::{Duration, Instant};

use uuid::Uuid;

use crate::player::external::redact_url_credentials;
use crate::sdks::normalize_origin;

/// Constant streaming copy buffer size (64 KB).
const CHUNK_SIZE: usize = 64 * 1024;
/// Maximum simultaneous active desktop downloads.
const MAX_CONCURRENT_JOBS: usize = 2;
/// Maximum manual HTTP redirects followed per download.
const MAX_REDIRECTS: usize = 5;
/// Per-read/per-write socket timeout so stalled connections fail cleanly while healthy multi-hour
/// downloads continue indefinitely.
const DEFAULT_PER_READ_TIMEOUT: Duration = Duration::from_secs(30);
/// Minimum wall-clock interval between progress reports when percentage has not advanced by 1%.
const PROGRESS_MIN_INTERVAL: Duration = Duration::from_millis(500);

/// Progress snapshot emitted by [`start_job`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DesktopProgress {
    Running { bytes: u64, total: u64 },
    Done { bytes: u64, total: u64 },
    Failed { reason: String },
    Cancelled,
}

/// Queued desktop download event drained on the UI thread by [`crate::downloads::host`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopEvent {
    pub item_id: Uuid,
    pub job_id: i64,
    pub progress: DesktopProgress,
}

static NEXT_JOB_ID: AtomicI64 = AtomicI64::new(1);
static CANCEL_FLAGS: LazyLock<Mutex<HashMap<i64, Arc<AtomicBool>>>> = LazyLock::new(Default::default);
static ACTIVE_SLOTS: LazyLock<(Mutex<usize>, Condvar)> = LazyLock::new(|| (Mutex::new(0), Condvar::new()));
static EVENTS: LazyLock<Mutex<Vec<DesktopEvent>>> = LazyLock::new(Default::default);

/// Returns the app-owned downloads root directory for the current desktop OS.
///
/// - Windows: `%LOCALAPPDATA%\Remux\downloads`
/// - macOS: `~/Library/Application Support/Remux/downloads`
/// - Linux: `$XDG_DATA_HOME/remux/downloads` or `~/.local/share/remux/downloads`
pub fn downloads_root_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
            return PathBuf::from(local).join("Remux").join("downloads");
        }
        if let Some(profile) = std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
            return PathBuf::from(profile)
                .join("AppData")
                .join("Local")
                .join("Remux")
                .join("downloads");
        }
        std::env::temp_dir().join("Remux").join("downloads")
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            return PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("Remux")
                .join("downloads");
        }
        std::env::temp_dir().join("Remux").join("downloads")
    }
    #[cfg(target_os = "linux")]
    {
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
            return PathBuf::from(xdg).join("remux").join("downloads");
        }
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            return PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("remux")
                .join("downloads");
        }
        std::env::temp_dir().join("remux").join("downloads")
    }
}

/// Strictly builds a UUID-named item folder directly under `root` (zero path traversal).
pub fn safe_item_folder(root: &Path, id: Uuid) -> PathBuf {
    root.join(id.simple().to_string())
}

/// Builds a job-specific staging path `<dest>.<job_id>.part` so a cancelled job and a retry never
/// collide on the same temporary file.
pub fn part_path_for(dest_path: &Path, job_id: i64) -> PathBuf {
    let mut os = OsString::from(dest_path.as_os_str());
    os.push(format!(".{job_id}.part"));
    PathBuf::from(os)
}

#[cfg(windows)]
fn backup_path_for(dest_path: &Path, job_id: i64) -> PathBuf {
    let mut os = OsString::from(dest_path.as_os_str());
    os.push(format!(".{job_id}.bak"));
    PathBuf::from(os)
}

/// Removes orphaned `*.part` and `*.bak` staging files inside UUID item folders under `root`.
/// Called once during startup reconciliation.
pub fn cleanup_orphaned_part_files(root: &Path) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let folder = entry.path();
        if !folder.is_dir() {
            continue;
        }
        let Ok(files) = fs::read_dir(&folder) else {
            continue;
        };
        for file in files.flatten() {
            let path = file.path();
            if path.is_file()
                && let Some(name) = path.file_name().and_then(|s| s.to_str())
                && (name.ends_with(".part") || name.ends_with(".bak"))
            {
                let _ = fs::remove_file(&path);
            }
        }
    }
}

/// Allocates a unique positive desktop download job id.
pub fn next_job_id() -> i64 {
    NEXT_JOB_ID.fetch_add(1, Ordering::Relaxed)
}

/// Requests cancellation of desktop job `job_id`. Safe to call for unknown or finished jobs.
pub fn cancel_job(job_id: i64) {
    if let Ok(flags) = CANCEL_FLAGS.lock()
        && let Some(flag) = flags.get(&job_id)
    {
        flag.store(true, Ordering::Release);
    }
    let (_, cvar) = &*ACTIVE_SLOTS;
    cvar.notify_all();
}

/// Drains pending desktop progress events for the UI thread.
pub fn drain_events() -> Vec<DesktopEvent> {
    EVENTS
        .lock()
        .map(|mut q| std::mem::take(&mut *q))
        .unwrap_or_default()
}

/// Enqueues a desktop download job for `item_id` and routes progress events to [`drain_events`].
pub fn enqueue_item_job(
    item_id: Uuid,
    url: String,
    dest_path: PathBuf,
    headers: Vec<(String, String)>,
) -> i64 {
    let job_id = next_job_id();
    start_job(job_id, url, dest_path, headers, move |progress| {
        if let Ok(mut queue) = EVENTS.lock() {
            queue.push(DesktopEvent {
                item_id,
                job_id,
                progress,
            });
        }
    });
    job_id
}

/// Starts a streaming HTTP download on a dedicated worker thread with bounded concurrency,
/// origin-checked redirect handling, per-chunk cancellation, and safe `.part` -> final swap.
pub fn start_job(
    job_id: i64,
    url: String,
    dest_path: PathBuf,
    headers: Vec<(String, String)>,
    on_progress: impl Fn(DesktopProgress) + Send + Sync + 'static,
) {
    let cancel = Arc::new(AtomicBool::new(false));
    if let Ok(mut flags) = CANCEL_FLAGS.lock() {
        flags.insert(job_id, cancel.clone());
    }
    let on_progress: Arc<dyn Fn(DesktopProgress) + Send + Sync> = Arc::new(on_progress);
    let thread_progress = on_progress.clone();

    let spawn_result = std::thread::Builder::new()
        .name(format!("remux-dl-{job_id}"))
        .spawn(move || {
            let _cleanup = JobFlagCleanup(job_id);
            let Some(_slot) = acquire_slot(&cancel) else {
                thread_progress(DesktopProgress::Cancelled);
                return;
            };
            match run_streaming_download_with_timeout(
                job_id,
                &url,
                &dest_path,
                &headers,
                &cancel,
                DEFAULT_PER_READ_TIMEOUT,
                &*thread_progress,
            ) {
                Ok(DownloadOutcome::Done { bytes, total }) => {
                    thread_progress(DesktopProgress::Done { bytes, total });
                }
                Ok(DownloadOutcome::Cancelled) => {
                    thread_progress(DesktopProgress::Cancelled);
                }
                Err(reason) => {
                    log::warn!(
                        "desktop download job {job_id} failed for {}: {reason}",
                        redact_url_credentials(&url)
                    );
                    thread_progress(DesktopProgress::Failed { reason });
                }
            }
        });

    if let Err(err) = spawn_result {
        if let Ok(mut flags) = CANCEL_FLAGS.lock() {
            flags.remove(&job_id);
        }
        on_progress(DesktopProgress::Failed {
            reason: format!("Could not start download worker: {err}"),
        });
    }
}

struct JobFlagCleanup(i64);

impl Drop for JobFlagCleanup {
    fn drop(&mut self) {
        if let Ok(mut flags) = CANCEL_FLAGS.lock() {
            flags.remove(&self.0);
        }
    }
}

struct ConcurrencySlot;

impl Drop for ConcurrencySlot {
    fn drop(&mut self) {
        let (lock, cvar) = &*ACTIVE_SLOTS;
        if let Ok(mut active) = lock.lock() {
            *active = active.saturating_sub(1);
            cvar.notify_one();
        }
    }
}

/// RAII guard guaranteeing a staging `.part` file is deleted on error, cancel, or unwind unless
/// explicitly disarmed after a successful replacement into `dest_path`.
struct PartGuard {
    path: PathBuf,
    armed: bool,
}

impl PartGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PartGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn acquire_slot(cancel: &AtomicBool) -> Option<ConcurrencySlot> {
    let (lock, cvar) = &*ACTIVE_SLOTS;
    let mut active = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    while *active >= MAX_CONCURRENT_JOBS {
        if cancel.load(Ordering::Acquire) {
            return None;
        }
        let (guard, _) = cvar
            .wait_timeout(active, Duration::from_millis(100))
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        active = guard;
    }
    if cancel.load(Ordering::Acquire) {
        return None;
    }
    *active += 1;
    Some(ConcurrencySlot)
}

enum DownloadOutcome {
    Done { bytes: u64, total: u64 },
    Cancelled,
}

fn is_credential_query_key(key: &str) -> bool {
    matches!(
        key.to_ascii_lowercase().as_str(),
        "api_key"
            | "apikey"
            | "token"
            | "access_token"
            | "x-emby-token"
            | "x-mediabrowser-token"
            | "auth"
            | "authorization"
    )
}

/// Strips sensitive session credential query parameters from `url` while preserving unrelated
/// CDN/signed parameters (such as `Expires`, `Signature`, `X-Amz-*`).
fn strip_credential_query_params(url: &mut url::Url) {
    let has_cred = url.query_pairs().any(|(k, _)| is_credential_query_key(&k));
    if !has_cred {
        return;
    }
    let kept: Vec<(String, String)> = url
        .query_pairs()
        .filter(|(k, _)| !is_credential_query_key(k))
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    if kept.is_empty() {
        url.set_query(None);
    } else {
        let mut pairs = url.query_pairs_mut();
        pairs.clear();
        for (k, v) in kept {
            pairs.append_pair(&k, &v);
        }
    }
}

/// Validates a redirect `Location` relative to `current`:
/// - rejects non-HTTP(S) schemes and missing hosts
/// - rejects HTTPS -> HTTP downgrades
/// - rejects any URL containing authority userinfo (`user:pass@host`)
/// - strips sensitive credential query parameters when redirecting across origins
pub(crate) fn validate_redirect_target(
    current: &url::Url,
    location: &str,
    initial_origin: &str,
) -> Result<url::Url, String> {
    let trimmed = location.trim();
    if trimmed.is_empty() {
        return Err("Empty redirect location".to_owned());
    }
    let mut next = current
        .join(trimmed)
        .map_err(|_| "Invalid redirect location".to_owned())?;
    if !matches!(next.scheme(), "http" | "https") || next.host_str().is_none() {
        return Err("Unsupported redirect scheme".to_owned());
    }
    if !next.username().is_empty() || next.password().is_some() {
        return Err("Blocked redirect containing URL userinfo".to_owned());
    }
    if current.scheme() == "https" && next.scheme() != "https" {
        return Err("Blocked insecure HTTPS to HTTP redirect".to_owned());
    }
    if !headers_allowed_for_url(initial_origin, &next) {
        strip_credential_query_params(&mut next);
    }
    Ok(next)
}

/// Returns true iff `target` shares the exact normalized `"scheme://host:port"` origin with
/// `initial_origin`, allowing origin-bound headers (including `Authorization`) to be sent.
pub(crate) fn headers_allowed_for_url(initial_origin: &str, target: &url::Url) -> bool {
    normalize_origin(target.as_str()).as_deref() == Some(initial_origin)
}

/// Safely replaces `dest_path` with completed `part_path` in the same directory.
/// On Windows, uses a same-directory backup swap so a failed rename restores any existing file
/// instead of leaving neither file behind.
pub(crate) fn replace_file_safely(part_path: &Path, dest_path: &Path, job_id: i64) -> Result<(), String> {
    #[cfg(not(windows))]
    {
        let _ = job_id;
        fs::rename(part_path, dest_path)
            .map_err(|err| format!("Could not finalize downloaded file: {err}"))
    }
    #[cfg(windows)]
    {
        if !dest_path.exists() {
            return fs::rename(part_path, dest_path)
                .map_err(|err| format!("Could not finalize downloaded file: {err}"));
        }
        let backup = backup_path_for(dest_path, job_id);
        let _ = fs::remove_file(&backup);
        fs::rename(dest_path, &backup)
            .map_err(|err| format!("Could not stage existing file for replacement: {err}"))?;
        match fs::rename(part_path, dest_path) {
            Ok(()) => {
                let _ = fs::remove_file(&backup);
                Ok(())
            }
            Err(err) => {
                // Roll back so an existing completed file is never lost.
                let _ = fs::rename(&backup, dest_path);
                Err(format!("Could not finalize downloaded file: {err}"))
            }
        }
    }
}

fn run_streaming_download_with_timeout(
    job_id: i64,
    initial_url: &str,
    dest_path: &Path,
    headers: &[(String, String)],
    cancel: &AtomicBool,
    per_read_timeout: Duration,
    on_progress: &(dyn Fn(DesktopProgress) + Send + Sync),
) -> Result<DownloadOutcome, String> {
    let _ = rustls::crypto::ring::default_provider().install_default();

    let mut current_url = url::Url::parse(initial_url.trim())
        .map_err(|_| "Invalid download URL".to_owned())?;
    if !matches!(current_url.scheme(), "http" | "https") || current_url.host_str().is_none() {
        return Err("Only http/https download URLs are supported".to_owned());
    }
    let initial_origin = normalize_origin(current_url.as_str())
        .ok_or_else(|| "Invalid download origin".to_owned())?;

    // Disable automatic redirects so we manually validate every hop and strip headers/query creds
    // cross-origin. Use per-read socket timeouts (NEVER `timeout_recv_body` / `timeout_global`)
    // so multi-GB downloads never abort mid-transfer while bytes keep arriving.
    let config = ureq::Agent::config_builder()
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_global(None)
        .timeout_per_call(None)
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .timeout_per_read(Some(per_read_timeout))
        .timeout_per_write(Some(per_read_timeout))
        .build();
    let agent = ureq::Agent::new_with_config(config);

    let response = {
        let mut redirects = 0usize;
        loop {
            if cancel.load(Ordering::Acquire) {
                return Ok(DownloadOutcome::Cancelled);
            }
            let mut req = agent.get(current_url.as_str());
            if headers_allowed_for_url(&initial_origin, &current_url) {
                for (name, value) in headers {
                    req = req.header(name.as_str(), value.as_str());
                }
            }
            let resp = req
                .call()
                .map_err(|err| format!("Network error: {err}"))?;
            let status = resp.status().as_u16();
            if matches!(status, 301 | 302 | 303 | 307 | 308) {
                if redirects >= MAX_REDIRECTS {
                    return Err("Too many redirects".to_owned());
                }
                let loc = resp
                    .headers()
                    .get(http::header::LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .ok_or_else(|| format!("Redirect HTTP {status} missing Location header"))?;
                current_url = validate_redirect_target(&current_url, loc, &initial_origin)?;
                redirects += 1;
                continue;
            }
            if status != 200 {
                return Err(format!("Server returned HTTP {status}"));
            }
            break resp;
        }
    };

    if cancel.load(Ordering::Acquire) {
        return Ok(DownloadOutcome::Cancelled);
    }

    let total: u64 = response
        .headers()
        .get(http::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0);

    if let Some(parent) = dest_path.parent() {
        fs::create_dir_all(parent).map_err(|err| format!("Could not prepare download folder: {err}"))?;
    }
    let part_path = part_path_for(dest_path, job_id);
    let _ = fs::remove_file(&part_path);
    let mut part_guard = PartGuard::new(part_path.clone());

    let mut file = File::create(&part_path)
        .map_err(|err| format!("Could not create partial file: {err}"))?;
    let mut reader = response.into_body().into_reader();
    let mut buf = vec![0u8; CHUNK_SIZE];
    let mut bytes: u64 = 0;
    let mut last_emit = Instant::now();
    let mut last_pct: u64 = 0;

    on_progress(DesktopProgress::Running { bytes: 0, total });

    let copy_result: Result<DownloadOutcome, String> = (|| {
        loop {
            if cancel.load(Ordering::Acquire) {
                return Ok(DownloadOutcome::Cancelled);
            }
            let n = reader
                .read(&mut buf)
                .map_err(|err| format!("Download read failed: {err}"))?;
            if n == 0 {
                break;
            }
            if cancel.load(Ordering::Acquire) {
                return Ok(DownloadOutcome::Cancelled);
            }
            file.write_all(&buf[..n])
                .map_err(|err| format!("Disk write failed: {err}"))?;
            bytes = bytes.saturating_add(n as u64);

            let pct = if total > 0 { (bytes.saturating_mul(100)) / total } else { 0 };
            let pct_advanced = total > 0 && pct > last_pct;
            if pct_advanced || last_emit.elapsed() >= PROGRESS_MIN_INTERVAL {
                last_pct = pct;
                last_emit = Instant::now();
                on_progress(DesktopProgress::Running { bytes, total });
            }
        }
        if cancel.load(Ordering::Acquire) {
            return Ok(DownloadOutcome::Cancelled);
        }
        if total > 0 && bytes < total {
            return Err(format!("Incomplete download ({bytes} of {total} bytes)"));
        }
        file.flush()
            .map_err(|err| format!("Disk flush failed: {err}"))?;
        Ok(DownloadOutcome::Done {
            bytes,
            total: total.max(bytes),
        })
    })();

    // Close handle before renaming or letting `PartGuard` remove the staging file (required on Windows).
    drop(file);

    match copy_result {
        Ok(DownloadOutcome::Done { bytes, total }) => {
            replace_file_safely(&part_path, dest_path, job_id)?;
            part_guard.disarm();
            Ok(DownloadOutcome::Done { bytes, total })
        }
        Ok(DownloadOutcome::Cancelled) => Ok(DownloadOutcome::Cancelled),
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;

    #[test]
    fn redirect_validation_blocks_downgrade_userinfo_and_strips_cross_origin_credentials() {
        let initial = url::Url::parse("https://media.example:8443/Videos/1/stream?api_key=secret").unwrap();
        let initial_origin = normalize_origin(initial.as_str()).unwrap();

        // Same-origin relative redirect keeps headers and query params.
        let same = validate_redirect_target(&initial, "/cdn/video.mkv?api_key=secret", &initial_origin).unwrap();
        assert!(headers_allowed_for_url(&initial_origin, &same));
        assert!(same.as_str().contains("api_key=secret"));

        // Cross-origin HTTPS redirect strips headers AND credential query params, keeping signed CDN params.
        let cross = validate_redirect_target(
            &initial,
            "https://cdn.other.example/file.mkv?api_key=leak1&X-Emby-Token=leak2&Expires=1800000&X-Amz-Signature=deadbeef",
            &initial_origin,
        )
        .unwrap();
        assert!(!headers_allowed_for_url(&initial_origin, &cross));
        assert!(!cross.as_str().contains("leak1"), "api_key must be stripped: {cross}");
        assert!(!cross.as_str().contains("leak2"), "X-Emby-Token must be stripped: {cross}");
        assert!(cross.as_str().contains("Expires=1800000"), "CDN Expires preserved: {cross}");
        assert!(cross.as_str().contains("X-Amz-Signature=deadbeef"), "CDN signature preserved: {cross}");

        // Rejects redirect containing URL userinfo.
        assert!(validate_redirect_target(&initial, "https://alice:pw@media.example:8443/video.mkv", &initial_origin).is_err());
        assert!(validate_redirect_target(&initial, "https://alice@cdn.other.example/video.mkv", &initial_origin).is_err());

        // HTTPS -> HTTP downgrade is blocked.
        assert!(validate_redirect_target(&initial, "http://media.example/video.mkv", &initial_origin).is_err());

        // Non-HTTP scheme is blocked.
        assert!(validate_redirect_target(&initial, "file:///etc/passwd", &initial_origin).is_err());
    }

    #[test]
    fn streaming_download_writes_part_atomically_renames_and_strips_headers_and_creds_on_cross_origin_redirect() {
        // Target server (different port = different origin).
        let target_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let target_port = target_listener.local_addr().unwrap().port();
        let payload = vec![b'A'; CHUNK_SIZE * 2 + 1234];
        let payload_len = payload.len();
        let target_payload = payload.clone();

        let target_thread = std::thread::spawn(move || {
            let (mut stream, _) = target_listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request_line = String::new();
            let _ = reader.read_line(&mut request_line);
            let mut saw_secret_header = false;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                if line.to_ascii_lowercase().starts_with("x-secret-custom:")
                    || line.to_ascii_lowercase().starts_with("authorization:")
                {
                    saw_secret_header = true;
                }
            }
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                target_payload.len()
            );
            stream.write_all(header.as_bytes()).unwrap();
            stream.write_all(&target_payload).unwrap();
            stream.flush().unwrap();
            (request_line, saw_secret_header)
        });

        // Initial origin server redirects to target_port with both api_key and signed CDN param.
        let origin_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin_port = origin_listener.local_addr().unwrap().port();
        let origin_thread = std::thread::spawn(move || {
            let (mut stream, _) = origin_listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut saw_custom_on_origin = false;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                if line.to_ascii_lowercase().starts_with("x-secret-custom:") {
                    saw_custom_on_origin = true;
                }
            }
            let resp = format!(
                "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{target_port}/media.mkv?api_key=shouldstrip&Signature=keepme\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            stream.write_all(resp.as_bytes()).unwrap();
            stream.flush().unwrap();
            saw_custom_on_origin
        });

        let temp_root = std::env::temp_dir().join(format!("remux-dl-test-{}", Uuid::new_v4().simple()));
        let folder = safe_item_folder(&temp_root, Uuid::new_v4());
        let dest = folder.join("video");
        let job_id = 77;
        let part = part_path_for(&dest, job_id);

        let url = format!("http://127.0.0.1:{origin_port}/Videos/1/stream");
        let headers = vec![
            ("X-Secret-Custom".to_owned(), "secret-val".to_owned()),
            ("Authorization".to_owned(), "MediaBrowser Token=\"tok\"".to_owned()),
        ];
        let cancel = AtomicBool::new(false);
        let events = Mutex::new(Vec::new());
        let outcome = run_streaming_download_with_timeout(
            job_id,
            &url,
            &dest,
            &headers,
            &cancel,
            DEFAULT_PER_READ_TIMEOUT,
            &|ev| {
                events.lock().unwrap().push(ev);
            },
        )
        .unwrap();

        assert!(origin_thread.join().unwrap(), "origin should receive origin-bound header");
        let (target_req_line, target_saw_header) = target_thread.join().unwrap();
        assert!(!target_saw_header, "cross-origin redirect target must NOT receive headers");
        assert!(!target_req_line.contains("shouldstrip"), "api_key must not leak cross-origin: {target_req_line}");
        assert!(target_req_line.contains("Signature=keepme"), "CDN signature must remain: {target_req_line}");
        assert!(matches!(outcome, DownloadOutcome::Done { bytes, total } if bytes == payload_len as u64 && total == payload_len as u64));
        assert!(dest.exists(), "final file should exist");
        assert!(!part.exists(), ".part file should be renamed away");
        assert_eq!(fs::read(&dest).unwrap(), payload);

        let _ = fs::remove_dir_all(&temp_root);
    }

    #[test]
    fn streaming_download_supports_long_transfers_exceeding_per_read_timeout() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        // 4 chunks spaced 120ms apart = ~480ms total > 300ms per-read timeout.
        let chunks = 4usize;
        let chunk_len = 1024usize;
        let total_len = chunks * chunk_len;
        let srv = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
            }
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {total_len}\r\nConnection: close\r\n\r\n"
            );
            stream.write_all(header.as_bytes()).unwrap();
            let chunk = vec![b'Z'; chunk_len];
            for _ in 0..chunks {
                std::thread::sleep(Duration::from_millis(120));
                stream.write_all(&chunk).unwrap();
                stream.flush().unwrap();
            }
        });

        let temp_root = std::env::temp_dir().join(format!("remux-dl-long-{}", Uuid::new_v4().simple()));
        let dest = safe_item_folder(&temp_root, Uuid::new_v4()).join("video");
        let cancel = AtomicBool::new(false);
        let outcome = run_streaming_download_with_timeout(
            88,
            &format!("http://127.0.0.1:{port}/slow.mkv"),
            &dest,
            &[],
            &cancel,
            Duration::from_millis(300),
            &|_| {},
        )
        .unwrap();
        srv.join().unwrap();

        assert!(matches!(outcome, DownloadOutcome::Done { bytes, .. } if bytes == total_len as u64));
        assert_eq!(fs::read(&dest).unwrap().len(), total_len);
        let _ = fs::remove_dir_all(&temp_root);
    }

    #[test]
    fn retry_replaces_existing_file_cleanly_and_preserves_existing_on_failure() {
        let temp_root = std::env::temp_dir().join(format!("remux-dl-replace-{}", Uuid::new_v4().simple()));
        let folder = safe_item_folder(&temp_root, Uuid::new_v4());
        fs::create_dir_all(&folder).unwrap();
        let dest = folder.join("video");
        fs::write(&dest, b"original-good-video").unwrap();

        // Failed download leaves original file untouched and removes job-specific .part.
        let err_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let err_port = err_listener.local_addr().unwrap().port();
        let err_srv = std::thread::spawn(move || {
            let (mut stream, _) = err_listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
            }
            // Send truncated body (claims 100 bytes, closes after 5).
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\nshort")
                .unwrap();
        });
        let cancel = AtomicBool::new(false);
        let failed = run_streaming_download_with_timeout(
            101,
            &format!("http://127.0.0.1:{err_port}/retry"),
            &dest,
            &[],
            &cancel,
            DEFAULT_PER_READ_TIMEOUT,
            &|_| {},
        );
        err_srv.join().unwrap();
        assert!(failed.is_err());
        assert_eq!(fs::read(&dest).unwrap(), b"original-good-video");
        assert!(!part_path_for(&dest, 101).exists());

        // Successful retry replaces existing file cleanly without leaving .part or .bak.
        let ok_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let ok_port = ok_listener.local_addr().unwrap().port();
        let ok_srv = std::thread::spawn(move || {
            let (mut stream, _) = ok_listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
            }
            let body = b"new-video-payload";
            let hdr = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(hdr.as_bytes()).unwrap();
            stream.write_all(body).unwrap();
        });
        let ok = run_streaming_download_with_timeout(
            102,
            &format!("http://127.0.0.1:{ok_port}/retry"),
            &dest,
            &[],
            &cancel,
            DEFAULT_PER_READ_TIMEOUT,
            &|_| {},
        )
        .unwrap();
        ok_srv.join().unwrap();
        assert!(matches!(ok, DownloadOutcome::Done { bytes: 17, total: 17 }));
        assert_eq!(fs::read(&dest).unwrap(), b"new-video-payload");
        assert!(!part_path_for(&dest, 102).exists());

        // Startup orphan cleanup removes stale .part/.bak while keeping completed video.
        let orphan = folder.join("video.999.part");
        fs::write(&orphan, b"stale").unwrap();
        cleanup_orphaned_part_files(&temp_root);
        assert!(!orphan.exists());
        assert!(dest.exists());

        let _ = fs::remove_dir_all(&temp_root);
    }

    #[test]
    fn streaming_download_removes_part_file_on_http_error() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let srv = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
            }
            stream
                .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .unwrap();
        });

        let temp_root = std::env::temp_dir().join(format!("remux-dl-err-{}", Uuid::new_v4().simple()));
        let dest = safe_item_folder(&temp_root, Uuid::new_v4()).join("video");
        let part = part_path_for(&dest, 55);
        let cancel = AtomicBool::new(false);
        let err = run_streaming_download_with_timeout(
            55,
            &format!("http://127.0.0.1:{port}/missing"),
            &dest,
            &[],
            &cancel,
            DEFAULT_PER_READ_TIMEOUT,
            &|_| {},
        );
        srv.join().unwrap();

        assert!(err.is_err());
        assert!(!dest.exists());
        assert!(!part.exists());
        let _ = fs::remove_dir_all(&temp_root);
    }

    #[test]
    fn streaming_download_cancels_mid_transfer_and_removes_part_file() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let total_len = CHUNK_SIZE * 4;
        let srv = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
            }
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {total_len}\r\nConnection: close\r\n\r\n"
            );
            let _ = stream.write_all(header.as_bytes());
            let chunk = vec![b'B'; CHUNK_SIZE];
            for _ in 0..4 {
                if stream.write_all(&chunk).is_err() {
                    break;
                }
                let _ = stream.flush();
                std::thread::sleep(Duration::from_millis(50));
            }
        });

        let temp_root = std::env::temp_dir().join(format!("remux-dl-cancel-{}", Uuid::new_v4().simple()));
        let dest = safe_item_folder(&temp_root, Uuid::new_v4()).join("video");
        let part = part_path_for(&dest, 66);
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_on_progress = cancel.clone();

        let outcome = run_streaming_download_with_timeout(
            66,
            &format!("http://127.0.0.1:{port}/movie.mkv"),
            &dest,
            &[],
            &cancel,
            DEFAULT_PER_READ_TIMEOUT,
            &move |ev| {
                if matches!(ev, DesktopProgress::Running { bytes, .. } if bytes > 0) {
                    cancel_on_progress.store(true, Ordering::Release);
                }
            },
        )
        .unwrap();
        let _ = srv.join();

        assert!(matches!(outcome, DownloadOutcome::Cancelled));
        assert!(!dest.exists(), "cancelled download must not produce final file");
        assert!(!part.exists(), "cancelled download must remove .part file");
        let _ = fs::remove_dir_all(&temp_root);
    }
}
