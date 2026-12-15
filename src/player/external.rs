//! External player handoff helpers for desktop, mobile, TV, and web platforms.
//!
//! Validates stream URLs strictly (`http://` / `https://` only, no control chars or shell
//! metacharacters), detects and redacts embedded session credentials, and launches either via
//! direct argument-vector process spawn (never a shell) or percent-encoded deep-link URL schemes.

use crate::player::selector::PlatformTarget;

/// Supported external video players for playback handoff.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExternalPlayer {
    Vlc,
    Mpv,
    Infuse,
    Iina,
}

impl ExternalPlayer {
    pub fn label(self) -> &'static str {
        match self {
            Self::Vlc => "VLC",
            Self::Mpv => "mpv",
            Self::Infuse => "Infuse",
            Self::Iina => "IINA",
        }
    }

    /// Returns the external players appropriate for `platform`, in recommended order.
    pub fn available_for_platform(platform: PlatformTarget) -> Vec<ExternalPlayer> {
        match platform {
            PlatformTarget::Windows => vec![Self::Vlc, Self::Mpv],
            PlatformTarget::Linux => vec![Self::Mpv, Self::Vlc],
            PlatformTarget::Macos => vec![Self::Iina, Self::Infuse, Self::Vlc, Self::Mpv],
            PlatformTarget::Ios => vec![Self::Infuse, Self::Vlc],
            // Android uses `open_url` (`Uri.parse`), which supports `vlc://` without raw `intent:` URIs.
            PlatformTarget::AndroidPhone | PlatformTarget::AndroidTv => vec![Self::Vlc],
            PlatformTarget::Web => vec![Self::Vlc, Self::Iina, Self::Infuse],
        }
    }

    /// Whether this player is available on the current runtime platform.
    #[allow(dead_code)]
    pub fn available_on_current_platform(self) -> bool {
        Self::available_for_platform(current_platform()).contains(&self)
    }
}

/// Returns the current compilation/runtime `PlatformTarget`.
pub fn current_platform() -> PlatformTarget {
    if cfg!(target_arch = "wasm32") {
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
    }
}

/// Returns the list of external players offered on the current platform.
pub fn available_on_current() -> Vec<ExternalPlayer> {
    ExternalPlayer::available_for_platform(current_platform())
}

/// Validates that `stream_url` is a clean `http://` or `https://` URL free of control characters
/// and shell metacharacters.
pub fn validate_stream_url(stream_url: &str) -> Option<url::Url> {
    let trimmed = stream_url.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.chars().any(|c| {
        c.is_control()
            || c.is_whitespace()
            || matches!(c, '`' | '$' | ';' | '|' | '<' | '>' | '"' | '\'' | '\\')
    }) {
        return None;
    }
    let parsed = url::Url::parse(trimmed).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") || !parsed.has_host() {
        return None;
    }
    Some(parsed)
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

/// Returns true if `url` embeds session credentials in its query string (`api_key`, `token`,
/// `X-Emby-Token`, `X-MediaBrowser-Token`, etc.) or authority userinfo (`user:pass@host`).
pub fn url_contains_credentials(url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url.trim()) else {
        return false;
    };
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return true;
    }
    parsed
        .query_pairs()
        .any(|(key, value)| is_credential_query_key(&key) && !value.is_empty())
}

/// Returns a log-safe copy of `url` with userinfo and sensitive query parameter values redacted.
#[allow(dead_code)]
pub fn redact_url_credentials(url: &str) -> String {
    let Ok(mut parsed) = url::Url::parse(url.trim()) else {
        return url.split('?').next().unwrap_or_default().to_owned();
    };
    if !parsed.username().is_empty() || parsed.password().is_some() {
        let _ = parsed.set_username("");
        let _ = parsed.set_password(None);
    }
    let pairs: Vec<(String, String)> = parsed
        .query_pairs()
        .map(|(k, v)| {
            if is_credential_query_key(&k) {
                (k.into_owned(), "REDACTED".to_owned())
            } else {
                (k.into_owned(), v.into_owned())
            }
        })
        .collect();
    if !pairs.is_empty() {
        let mut ser = parsed.query_pairs_mut();
        ser.clear();
        for (k, v) in pairs {
            ser.append_pair(&k, &v);
        }
    }
    parsed.to_string()
}

fn sanitize_title(title: Option<&str>) -> Option<String> {
    let clean: String = title?
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_owned();
    (!clean.is_empty()).then_some(clean)
}

/// Percent-encodes UTF-8 bytes according to RFC 3986 unreserved characters.
fn percent_encode(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for &byte in input.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0F) as usize] as char);
        }
    }
    out
}

/// Builds a deep-link handoff URL for URL-scheme external players.
///
/// Returns `None` if `stream_url` fails validation or if `player` launches via a direct desktop
/// executable (`ExternalPlayer::Mpv`) rather than a URI scheme.
pub fn build_handoff_url(player: ExternalPlayer, stream_url: &str, _title: Option<&str>) -> Option<String> {
    let parsed = validate_stream_url(stream_url)?;
    let clean = parsed.as_str();
    match player {
        ExternalPlayer::Vlc => Some(format!("vlc://{clean}")),
        ExternalPlayer::Infuse => Some(format!("infuse://x-callback-url/play?url={}", percent_encode(clean))),
        ExternalPlayer::Iina => Some(format!("iina://weblink?url={}", percent_encode(clean))),
        ExternalPlayer::Mpv => None,
    }
}

/// Launches `player` with `stream_url` (and optional display `title`).
///
/// On desktop targets, `Mpv` and `Vlc` spawn executables directly via `std::process::Command`
/// using an explicit argument vector (never invoking a shell). URL-scheme players open via NSH's
/// `open_url`.
pub fn launch_external(player: ExternalPlayer, stream_url: &str, title: Option<&str>) -> Result<(), String> {
    let parsed = validate_stream_url(stream_url)
        .ok_or_else(|| "Only valid http/https stream URLs can be handed off".to_owned())?;
    let clean_url = parsed.as_str();
    let clean_title = sanitize_title(title);

    #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
    match player {
        ExternalPlayer::Mpv => {
            let mut args: Vec<String> = Vec::new();
            if let Some(t) = &clean_title {
                args.push(format!("--force-media-title={t}"));
            }
            args.push("--".to_owned());
            args.push(clean_url.to_owned());
            return spawn_first(&desktop_mpv_candidates(), &args)
                .map_err(|err| format!("Could not launch mpv: {err}"));
        }
        ExternalPlayer::Vlc => {
            let mut args: Vec<String> = Vec::new();
            if let Some(t) = &clean_title {
                args.push("--meta-title".to_owned());
                args.push(t.clone());
            }
            args.push("--".to_owned());
            args.push(clean_url.to_owned());
            if spawn_first(&desktop_vlc_candidates(), &args).is_ok() {
                return Ok(());
            }
            // Fall through to `vlc://` URL handler if the executable was not on PATH / default dir.
        }
        ExternalPlayer::Infuse | ExternalPlayer::Iina => {}
    }

    let handoff = build_handoff_url(player, clean_url, clean_title.as_deref())
        .ok_or_else(|| format!("{} is not supported on this platform", player.label()))?;
    let _ = nsh_core::prelude::open_url(handoff);
    Ok(())
}

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
fn desktop_mpv_candidates() -> Vec<&'static str> {
    #[cfg(target_os = "windows")]
    {
        vec!["mpv", "mpv.exe", r"C:\Program Files\mpv\mpv.exe"]
    }
    #[cfg(target_os = "macos")]
    {
        vec!["mpv", "/opt/homebrew/bin/mpv", "/usr/local/bin/mpv"]
    }
    #[cfg(target_os = "linux")]
    {
        vec!["mpv"]
    }
}

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
fn desktop_vlc_candidates() -> Vec<&'static str> {
    #[cfg(target_os = "windows")]
    {
        vec![
            "vlc",
            r"C:\Program Files\VideoLAN\VLC\vlc.exe",
            r"C:\Program Files (x86)\VideoLAN\VLC\vlc.exe",
        ]
    }
    #[cfg(target_os = "macos")]
    {
        vec!["/Applications/VLC.app/Contents/MacOS/VLC", "vlc"]
    }
    #[cfg(target_os = "linux")]
    {
        vec!["vlc"]
    }
}

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
fn spawn_first(candidates: &[&str], args: &[String]) -> Result<(), std::io::Error> {
    let mut last_err = None;
    for program in candidates {
        match std::process::Command::new(program).args(args).spawn() {
            Ok(_) => return Ok(()),
            Err(err) => last_err = Some(err),
        }
    }
    Err(last_err.unwrap_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "executable not found")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_http_and_https_and_rejects_unsafe_urls() {
        assert!(validate_stream_url("https://media.example.com:8096/Videos/123/stream?static=true&api_key=abc").is_some());
        assert!(validate_stream_url("http://192.168.1.50:8096/stream.mkv").is_some());

        assert!(validate_stream_url("").is_none());
        assert!(validate_stream_url("   ").is_none());
        assert!(validate_stream_url("file:///etc/passwd").is_none());
        assert!(validate_stream_url("javascript:alert(1)").is_none());
        assert!(validate_stream_url("data:text/html,hi").is_none());
        assert!(validate_stream_url("https://example.com/v.mkv;rm -rf /").is_none());
        assert!(validate_stream_url("https://example.com/v.mkv|cat").is_none());
        assert!(validate_stream_url("https://example.com/v.mkv\n--script=evil").is_none());
        assert!(validate_stream_url("https://example.com/v.mkv$(id)").is_none());
        assert!(validate_stream_url("not a url").is_none());
    }

    #[test]
    fn builds_percent_encoded_handoff_urls() {
        let url = "https://host.example/Videos/1/stream?static=true&api_key=k1";

        assert_eq!(
            build_handoff_url(ExternalPlayer::Vlc, url, Some("Test Movie")).as_deref(),
            Some("vlc://https://host.example/Videos/1/stream?static=true&api_key=k1")
        );
        assert_eq!(
            build_handoff_url(ExternalPlayer::Infuse, url, None).as_deref(),
            Some("infuse://x-callback-url/play?url=https%3A%2F%2Fhost.example%2FVideos%2F1%2Fstream%3Fstatic%3Dtrue%26api_key%3Dk1")
        );
        assert_eq!(
            build_handoff_url(ExternalPlayer::Iina, url, None).as_deref(),
            Some("iina://weblink?url=https%3A%2F%2Fhost.example%2FVideos%2F1%2Fstream%3Fstatic%3Dtrue%26api_key%3Dk1")
        );
        assert_eq!(build_handoff_url(ExternalPlayer::Mpv, url, None), None);
        assert_eq!(build_handoff_url(ExternalPlayer::Infuse, "file:///tmp/x.mkv", None), None);
    }

    #[test]
    fn detects_and_redacts_url_credentials() {
        assert!(url_contains_credentials("https://host/Videos/1/stream?static=true&api_key=secret123"));
        assert!(url_contains_credentials("https://host/Videos/1/stream?X-Emby-Token=tok"));
        assert!(url_contains_credentials("https://host/Videos/1/stream?X-MediaBrowser-Token=tok"));
        assert!(url_contains_credentials("https://host/Videos/1/stream?token=abc"));
        assert!(url_contains_credentials("https://user:pass@host/Videos/1/stream"));
        assert!(!url_contains_credentials("https://host/Videos/1/stream?static=true"));
        assert!(!url_contains_credentials("not a url"));

        let redacted = redact_url_credentials("https://alice:pw@host/Videos/1/stream?static=true&api_key=secret123&X-Emby-Token=xyz");
        assert!(!redacted.contains("secret123"));
        assert!(!redacted.contains("xyz"));
        assert!(!redacted.contains("alice"));
        assert!(!redacted.contains("pw"));
        assert!(redacted.contains("static=true"));
        assert!(redacted.contains("api_key=REDACTED"));
        assert!(redacted.contains("X-Emby-Token=REDACTED"));
    }

    #[test]
    fn platform_availability_matches_target_os() {
        assert_eq!(
            ExternalPlayer::available_for_platform(PlatformTarget::Windows),
            vec![ExternalPlayer::Vlc, ExternalPlayer::Mpv]
        );
        assert_eq!(
            ExternalPlayer::available_for_platform(PlatformTarget::Macos),
            vec![ExternalPlayer::Iina, ExternalPlayer::Infuse, ExternalPlayer::Vlc, ExternalPlayer::Mpv]
        );
        assert_eq!(
            ExternalPlayer::available_for_platform(PlatformTarget::Ios),
            vec![ExternalPlayer::Infuse, ExternalPlayer::Vlc]
        );
        assert_eq!(
            ExternalPlayer::available_for_platform(PlatformTarget::AndroidTv),
            vec![ExternalPlayer::Vlc]
        );
        assert_eq!(
            ExternalPlayer::available_for_platform(PlatformTarget::Linux),
            vec![ExternalPlayer::Mpv, ExternalPlayer::Vlc]
        );
        assert_eq!(
            ExternalPlayer::available_for_platform(PlatformTarget::Web),
            vec![ExternalPlayer::Vlc, ExternalPlayer::Iina, ExternalPlayer::Infuse]
        );
    }
}
