//! Allow-listed user `mpv.conf` loader for desktop platforms (Windows, macOS, Linux).
//!
//! Only safe playback, scaling, tone-mapping, caching, audio, and subtitle options are accepted.
//! Keys that can execute code, load scripts/shaders, open IPC sockets, or touch the filesystem
//! are strictly rejected.

use std::path::PathBuf;

/// Safe mpv option names permitted from a user's `mpv.conf`.
pub const ALLOWED_OPTIONS: &[&str] = &[
    "hwdec",
    "tone-mapping",
    "tone-mapping-param",
    "target-peak",
    "gamut-mapping-mode",
    "deband",
    "deband-iterations",
    "scale",
    "cscale",
    "dscale",
    "tscale",
    "interpolation",
    "video-sync",
    "audio-channels",
    "audio-spdif",
    "audio-exclusive",
    "volume-max",
    "cache-secs",
    "demuxer-max-bytes",
    "demuxer-max-back-bytes",
    "sub-font",
    "sub-font-size",
    "sub-ass-override",
    "sub-ass-force-margins",
    "alang",
    "slang",
];

/// Returns the platform-standard path to Remux's user `mpv.conf`.
#[cfg_attr(not(any(target_os = "windows", target_os = "macos", target_os = "linux")), allow(dead_code))]
pub fn config_path() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("APPDATA")
            .filter(|v| !v.is_empty())
            .map(|dir| PathBuf::from(dir).join("Remux").join("mpv.conf"))
    }
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(|home| PathBuf::from(home).join("Library").join("Application Support").join("Remux").join("mpv.conf"))
    }
    #[cfg(target_os = "linux")]
    {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(xdg).join("remux").join("mpv.conf"));
        }
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(|home| PathBuf::from(home).join(".config").join("remux").join("mpv.conf"))
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        None
    }
}

/// Loads and parses allow-listed options from the user's `mpv.conf`, if present.
#[cfg_attr(not(any(target_os = "windows", target_os = "macos", target_os = "linux")), allow(dead_code))]
pub fn load_user_mpv_conf() -> Vec<(String, String)> {
    let Some(path) = config_path() else {
        return Vec::new();
    };
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => {
            log::warn!("mpv.conf at {} could not be read: {error}", path.display());
            return Vec::new();
        }
    };
    let options = parse_mpv_conf(&text);
    if !options.is_empty() {
        log::info!("loaded {} allow-listed options from {}", options.len(), path.display());
    }
    options
}

/// Parses an `mpv.conf` body and returns only allow-listed `(key, value)` pairs.
#[cfg_attr(not(any(target_os = "windows", target_os = "macos", target_os = "linux")), allow(dead_code))]
pub fn parse_mpv_conf(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for raw_line in text.split('\n') {
        // Strip a single trailing CR from Windows CRLF line endings; any remaining CR/NUL/control
        // characters inside the line are rejected below.
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if contains_control(line) {
            continue;
        }
        let cleaned = strip_inline_comment(line).trim();
        if cleaned.is_empty() || cleaned.starts_with('[') {
            continue;
        }
        let (raw_key, raw_value) = match cleaned.split_once('=') {
            Some((key, value)) => (key.trim(), value.trim()),
            None => (cleaned, "yes"),
        };
        let key = raw_key.strip_prefix("--").unwrap_or(raw_key).trim();
        if !ALLOWED_OPTIONS.contains(&key) {
            continue;
        }
        let value = strip_matching_quotes(raw_value).trim();
        if value.is_empty() || contains_control(value) {
            continue;
        }
        out.push((key.to_owned(), value.to_owned()));
    }
    out
}

fn contains_control(text: &str) -> bool {
    text.chars().any(|c| c == '\0' || c == '\r' || c == '\n' || (c.is_control() && c != '\t'))
}

fn strip_inline_comment(line: &str) -> &str {
    let mut quote: Option<char> = None;
    for (idx, ch) in line.char_indices() {
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => {}
            None if ch == '"' || ch == '\'' => quote = Some(ch),
            None if ch == '#' => return &line[..idx],
            None => {}
        }
    }
    line
}

fn strip_matching_quotes(value: &str) -> &str {
    if value.len() >= 2 {
        if (value.starts_with('"') && value.ends_with('"')) || (value.starts_with('\'') && value.ends_with('\'')) {
            return &value[1..value.len() - 1];
        }
    }
    value
}

/// Parses `"headers"` from a player `source` JSON payload (array of `[name, value]` pairs,
/// array of `"Name: Value"` lines, or object map) into individual sanitized `"Name: Value"`
/// entries suitable for mpv's `change-list http-header-fields append`, stripping NUL/CR/LF while
/// preserving commas inside header values.
#[cfg_attr(not(any(target_os = "windows", target_os = "linux")), allow(dead_code))]
pub fn parse_http_headers(value: Option<&serde_json::Value>) -> Vec<String> {
    let Some(value) = value else {
        return Vec::new();
    };
    let sanitize = |s: &str| s.replace(['\0', '\r', '\n'], "");
    let mut entries = Vec::new();
    if let Some(map) = value.as_object() {
        for (k, v) in map {
            if let Some(val) = v.as_str() {
                let k = sanitize(k).trim().to_owned();
                let val = sanitize(val).trim().to_owned();
                if !k.is_empty() && !val.is_empty() {
                    entries.push(format!("{k}: {val}"));
                }
            }
        }
    } else if let Some(list) = value.as_array() {
        for item in list {
            if let Some(line) = item.as_str() {
                let line = sanitize(line).trim().to_owned();
                if !line.is_empty() {
                    entries.push(line);
                }
            } else if let Some(pair) = item.as_array()
                && let (Some(k), Some(v)) = (
                    pair.first().and_then(serde_json::Value::as_str),
                    pair.get(1).and_then(serde_json::Value::as_str),
                )
            {
                let k = sanitize(k).trim().to_owned();
                let v = sanitize(v).trim().to_owned();
                if !k.is_empty() && !v.is_empty() {
                    entries.push(format!("{k}: {v}"));
                }
            }
        }
    }
    entries
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_allow_listed_options_quotes_and_comments() {
        let conf = "\
# Global mpv settings
hwdec = auto-copy # inline comment
tone-mapping = \"bt.2446a\"
sub-font = 'Noto Sans'
--scale = ewa_lanczossharp
interpolation
cache-secs=60

[profile.hdr]
target-peak = 400
alang = jpn,eng
slang = eng
";
        let parsed = parse_mpv_conf(conf);
        assert_eq!(
            parsed,
            vec![
                ("hwdec".to_owned(), "auto-copy".to_owned()),
                ("tone-mapping".to_owned(), "bt.2446a".to_owned()),
                ("sub-font".to_owned(), "Noto Sans".to_owned()),
                ("scale".to_owned(), "ewa_lanczossharp".to_owned()),
                ("interpolation".to_owned(), "yes".to_owned()),
                ("cache-secs".to_owned(), "60".to_owned()),
                ("target-peak".to_owned(), "400".to_owned()),
                ("alang".to_owned(), "jpn,eng".to_owned()),
                ("slang".to_owned(), "eng".to_owned()),
            ]
        );
    }

    #[test]
    fn rejects_unsafe_keys_and_control_characters() {
        let conf = "\
script = /tmp/pwn.lua
scripts = /tmp/evil.js
input-ipc-server = /tmp/mpv.sock
log-file = /tmp/mpv.log
screenshot-directory = /tmp/shots
include = /etc/passwd
profile = gpu-hq
run = calc.exe
glsl-shaders = /tmp/shader.glsl
hwdec = auto\0copy
tone-mapping = reinhard\rbad
deband =
deband-iterations = 2
";
        let parsed = parse_mpv_conf(conf);
        assert_eq!(parsed, vec![("deband-iterations".to_owned(), "2".to_owned())]);
    }

    #[test]
    fn supports_crlf_line_endings_and_hash_inside_quotes() {
        let conf = "sub-font=\"Font #1\"\r\nvolume-max=150 # boost\r\n";
        let parsed = parse_mpv_conf(conf);
        assert_eq!(
            parsed,
            vec![
                ("sub-font".to_owned(), "Font #1".to_owned()),
                ("volume-max".to_owned(), "150".to_owned()),
            ]
        );
    }

    #[test]
    fn parse_http_headers_preserves_commas_and_strips_crlf() {
        let arr = serde_json::json!([
            ["CF-Access-Client-Id", "id-1"],
            ["Accept-Language", "en-US, en;q=0.9"],
            ["X-Injected", "ok\r\nEvil: 1"],
            "User-Agent: Remux"
        ]);
        assert_eq!(
            parse_http_headers(Some(&arr)),
            vec![
                "CF-Access-Client-Id: id-1".to_owned(),
                "Accept-Language: en-US, en;q=0.9".to_owned(),
                "X-Injected: okEvil: 1".to_owned(),
                "User-Agent: Remux".to_owned(),
            ]
        );
        let obj = serde_json::json!({ "X-Custom": "a,b,c" });
        assert_eq!(parse_http_headers(Some(&obj)), vec!["X-Custom: a,b,c".to_owned()]);
        assert!(parse_http_headers(None).is_empty());
    }
}
