//! Live Jellyfin / Remux WebSocket sync: listens for `UserDataChanged` and `LibraryChanged`
//! server push events so watched status, favorites, playback progress, and newly scanned media
//! stay in sync across devices in real time.

use std::collections::HashSet;
use std::time::Duration;

use nsh_core::prelude::*;
use serde_json::Value;
use uuid::Uuid;

use crate::player::sync_room::{self, SyncCommand, SyncGroupUpdate, SyncSession};

/// Default client KeepAlive heartbeat interval when the server does not send `ForceKeepAlive`.
const DEFAULT_KEEPALIVE_SECS: u64 = 30;
/// Minimum heartbeat interval enforced on server-requested `ForceKeepAlive` timeouts (seconds).
const MIN_KEEPALIVE_SECS: u64 = 5;
/// Outgoing Jellyfin/Remux KeepAlive frame.
const KEEPALIVE_PAYLOAD: &str = r#"{"MessageType":"KeepAlive"}"#;

/// Parsed server-push WebSocket events relevant to client state.
#[derive(Debug, Clone, PartialEq)]
pub enum ServerEvent {
    KeepAlive,
    ForceKeepAlive(u64),
    UserDataChanged(Vec<Uuid>),
    LibraryChanged(Vec<Uuid>),
    SyncPlayCommand(SyncCommand),
    SyncPlayGroupUpdate(SyncGroupUpdate),
}

/// Builds a `ws://` or `wss://` Jellyfin/Remux `/socket` URL from an HTTP(S) server base URL.
///
/// SECURITY: The returned URL contains the session `api_key` — never log it verbatim.
pub fn build_ws_url(base: &str, token: &str, device_id: &str) -> Option<String> {
    let token = token.trim();
    let device_id = device_id.trim();
    if token.is_empty() || device_id.is_empty() {
        return None;
    }
    let mut parsed = url::Url::parse(base.trim()).ok()?;
    let ws_scheme = match parsed.scheme() {
        "http" => "ws",
        "https" => "wss",
        _ => return None,
    };
    if parsed.host_str().is_none() {
        return None;
    }
    parsed.set_scheme(ws_scheme).ok()?;
    let base_path = parsed.path().trim_end_matches('/');
    let socket_path = if base_path.is_empty() {
        "/socket".to_owned()
    } else {
        format!("{base_path}/socket")
    };
    parsed.set_path(&socket_path);
    parsed.set_fragment(None);
    parsed.set_query(None);
    parsed
        .query_pairs_mut()
        .append_pair("api_key", token)
        .append_pair("deviceId", device_id);
    Some(parsed.to_string())
}

fn collect_uuids(values: Option<&Value>, out: &mut Vec<Uuid>, seen: &mut HashSet<Uuid>) {
    let Some(list) = values.and_then(Value::as_array) else {
        return;
    };
    for entry in list {
        if let Some(id) = entry.as_str().and_then(|s| Uuid::parse_str(s).ok())
            && seen.insert(id)
        {
            out.push(id);
        }
    }
}

fn ticks_to_ms(value: Option<&Value>) -> Option<f64> {
    let ticks = value?.as_i64()?;
    (ticks >= 0).then(|| ticks as f64 / 10_000.0)
}

fn parse_sync_play_command(data: &Value) -> Option<SyncCommand> {
    let command = data
        .get("Command")
        .or_else(|| data.get("command"))
        .and_then(Value::as_str)?
        .trim();
    let group_id = data
        .get("GroupId")
        .or_else(|| data.get("groupId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let position_ms = ticks_to_ms(data.get("PositionTicks").or_else(|| data.get("positionTicks")));
    let when_ms = data
        .get("When")
        .or_else(|| data.get("when"))
        .and_then(Value::as_str)
        .and_then(sync_room::parse_rfc3339_ms);
    match command.to_ascii_lowercase().as_str() {
        "unpause" | "play" => Some(SyncCommand::Play {
            group_id,
            position_ms,
            when_ms,
        }),
        "pause" => Some(SyncCommand::Pause {
            group_id,
            position_ms,
            when_ms,
        }),
        "seek" => Some(SyncCommand::Seek {
            group_id,
            position_ms: position_ms?,
            when_ms,
        }),
        "stop" => Some(SyncCommand::Stop { group_id }),
        _ => None,
    }
}

fn parse_sync_play_group_update(data: &Value) -> Option<SyncGroupUpdate> {
    let kind = data
        .get("Type")
        .or_else(|| data.get("type"))
        .and_then(Value::as_str)?
        .trim();
    let group_id = data
        .get("GroupId")
        .or_else(|| data.get("groupId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let inner = data.get("Data").or_else(|| data.get("data"));
    match kind {
        "GroupJoined" => {
            let group = inner
                .and_then(|v| sync_room::parse_sync_group_json(v, group_id.as_deref()))
                .or_else(|| sync_room::parse_sync_group_json(data, group_id.as_deref()))?;
            Some(SyncGroupUpdate::GroupJoined(group))
        }
        "UserJoined" => {
            let user = inner
                .and_then(|v| {
                    v.as_str()
                        .or_else(|| v.get("Username").and_then(Value::as_str))
                        .or_else(|| v.get("Name").and_then(Value::as_str))
                })
                .map(str::trim)
                .filter(|s| !s.is_empty())?
                .to_owned();
            Some(SyncGroupUpdate::UserJoined { group_id, user })
        }
        "UserLeft" => {
            let user = inner
                .and_then(|v| {
                    v.as_str()
                        .or_else(|| v.get("Username").and_then(Value::as_str))
                        .or_else(|| v.get("Name").and_then(Value::as_str))
                })
                .map(str::trim)
                .filter(|s| !s.is_empty())?
                .to_owned();
            Some(SyncGroupUpdate::UserLeft { group_id, user })
        }
        "GroupLeft" => Some(SyncGroupUpdate::GroupLeft { group_id }),
        "StateUpdate" => {
            let state = inner
                .and_then(|v| {
                    v.as_str()
                        .or_else(|| v.get("State").and_then(Value::as_str))
                        .or_else(|| v.get("state").and_then(Value::as_str))
                })
                .map(str::trim)
                .filter(|s| !s.is_empty())?
                .to_owned();
            Some(SyncGroupUpdate::StateUpdate { group_id, state })
        }
        "PlayQueue" => {
            let playlist_item_id = inner.and_then(|v| {
                let direct = v
                    .get("PlaylistItemId")
                    .or_else(|| v.get("playlistItemId"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                if direct.is_some() {
                    return direct;
                }
                let list = v
                    .get("Playlist")
                    .or_else(|| v.get("playlist"))
                    .and_then(Value::as_array)?;
                let idx = v
                    .get("PlayingItemIndex")
                    .or_else(|| v.get("playingItemIndex"))
                    .and_then(Value::as_u64)
                    .and_then(|i| usize::try_from(i).ok())
                    .unwrap_or(0);
                list.get(idx)
                    .or_else(|| list.first())
                    .and_then(|item| {
                        item.get("PlaylistItemId")
                            .or_else(|| item.get("playlistItemId"))
                            .and_then(Value::as_str)
                    })
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            });
            let position_ms = inner.and_then(|v| {
                ticks_to_ms(
                    v.get("StartPositionTicks")
                        .or_else(|| v.get("startPositionTicks"))
                        .or_else(|| v.get("PositionTicks"))
                        .or_else(|| v.get("positionTicks")),
                )
            });
            let inner_gid = inner
                .and_then(|v| v.get("GroupId").or_else(|| v.get("groupId")))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            Some(SyncGroupUpdate::PlayQueue {
                group_id: group_id.or(inner_gid),
                playlist_item_id,
                position_ms,
            })
        }
        _ => None,
    }
}

/// Parses a Jellyfin / Remux WebSocket JSON text frame into a [`ServerEvent`].
pub fn parse_ws_message(text: &str) -> Option<ServerEvent> {
    let value: Value = serde_json::from_str(text).ok()?;
    let kind = value.get("MessageType")?.as_str()?;
    match kind {
        "KeepAlive" => Some(ServerEvent::KeepAlive),
        "ForceKeepAlive" => {
            let secs = value.get("Data")?.as_u64()?;
            Some(ServerEvent::ForceKeepAlive(secs))
        }
        "UserDataChanged" => {
            let data = value.get("Data")?;
            let list = data.get("UserDataList").and_then(Value::as_array)?;
            let mut ids = Vec::with_capacity(list.len());
            let mut seen = HashSet::new();
            for entry in list {
                if let Some(id) = entry
                    .get("ItemId")
                    .and_then(Value::as_str)
                    .and_then(|s| Uuid::parse_str(s).ok())
                    && seen.insert(id)
                {
                    ids.push(id);
                }
            }
            Some(ServerEvent::UserDataChanged(ids))
        }
        "LibraryChanged" => {
            let data = value.get("Data")?;
            let mut ids = Vec::new();
            let mut seen = HashSet::new();
            collect_uuids(data.get("ItemsAdded"), &mut ids, &mut seen);
            collect_uuids(data.get("ItemsUpdated"), &mut ids, &mut seen);
            collect_uuids(data.get("ItemsRemoved"), &mut ids, &mut seen);
            Some(ServerEvent::LibraryChanged(ids))
        }
        "SyncPlayCommand" => {
            let data = value.get("Data")?;
            parse_sync_play_command(data).map(ServerEvent::SyncPlayCommand)
        }
        "SyncPlayGroupUpdate" => {
            let data = value.get("Data")?;
            parse_sync_play_group_update(data).map(ServerEvent::SyncPlayGroupUpdate)
        }
        _ => None,
    }
}

/// Exponential reconnect backoff in seconds: 2, 4, 8, 16, capped at 30s.
pub fn backoff_secs(attempt: u32) -> u64 {
    2u64.saturating_mul(1u64 << attempt.min(4)).min(30)
}

/// Computes the client heartbeat interval for a server `ForceKeepAlive(force_timeout_secs)` timeout.
/// Sends heartbeats at half the server disconnect timeout, with a 5-second floor.
pub fn keepalive_interval_secs(force_timeout_secs: u64) -> u64 {
    (force_timeout_secs / 2).max(MIN_KEEPALIVE_SECS)
}

fn is_current_authenticated_session(ws_session: &SyncSession) -> bool {
    if ws_session.session_gen != sync_room::current_session_gen() {
        return false;
    }
    untracked(crate::hooks::session)
        .is_some_and(|srv| ws_session.matches_account(&srv.address(), srv.user_id()))
}

fn dispatch_event(ws_session: &SyncSession, event: ServerEvent) {
    match event {
        ServerEvent::UserDataChanged(ids) => {
            if is_current_authenticated_session(ws_session) {
                crate::user_data::changed(ids.into_iter().map(Some));
            }
        }
        ServerEvent::LibraryChanged(_ids) => {
            if is_current_authenticated_session(ws_session) {
                crate::refresh::bump();
            }
        }
        ServerEvent::SyncPlayCommand(command) => {
            if is_current_authenticated_session(ws_session) {
                sync_room::apply_command(ws_session, command);
            }
        }
        ServerEvent::SyncPlayGroupUpdate(update) => {
            if is_current_authenticated_session(ws_session) {
                sync_room::apply_group_update(ws_session, update);
            }
        }
        ServerEvent::KeepAlive | ServerEvent::ForceKeepAlive(_) => {}
    }
}

/// Starts the live WebSocket sync lifecycle for the current shell session.
/// Cleaned up automatically when the shell unmounts or the user switches accounts.
pub fn start() {
    let stored = crate::hooks::server().to_stored();
    let device_id = crate::app_host::app_host().device_id.clone();
    let Some(ws_url) = build_ws_url(&stored.address, &stored.token, &device_id) else {
        return;
    };
    let ws_session = SyncSession::for_current(&stored.address, stored.user_id);

    #[cfg(not(target_arch = "wasm32"))]
    start_native(stored.address, ws_url, ws_session);

    #[cfg(target_arch = "wasm32")]
    start_web(ws_url, ws_session);
}

#[cfg(not(target_arch = "wasm32"))]
fn start_native(http_base: String, ws_url: String, ws_session: SyncSession) {
    use std::net::{Shutdown, TcpStream};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, mpsc};

    let custom_headers = url::Url::parse(&http_base)
        .ok()
        .map(|base_url| {
            let cfg = untracked(crate::settings::settings);
            crate::sdks::headers_for_origin(
                &base_url,
                cfg.custom_headers_origin.as_deref(),
                &cfg.custom_headers,
            )
            .into_iter()
            .filter(|(name, _)| {
                let lower = name.to_ascii_lowercase();
                !lower.starts_with("sec-websocket-") && lower != "proxy-authorization"
            })
            .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    let alive = Arc::new(AtomicBool::new(true));
    let active_tcp: Arc<Mutex<Option<TcpStream>>> = Arc::new(Mutex::new(None));
    let (tx, rx) = mpsc::channel::<ServerEvent>();
    let thread_alive = alive.clone();
    let thread_tcp = active_tcp.clone();

    cleanup(move || {
        alive.store(false, Ordering::Relaxed);
        if let Ok(mut guard) = active_tcp.lock()
            && let Some(stream) = guard.take()
        {
            let _ = stream.shutdown(Shutdown::Both);
        }
    });

    if let Err(err) = std::thread::Builder::new()
        .name("remux-ws".into())
        .spawn(move || native_loop(ws_url, custom_headers, thread_alive, thread_tcp, tx))
    {
        log::warn!("ws: failed to spawn sync thread: {err}");
        return;
    }

    let owner = Owner::current();
    spawn(async move {
        loop {
            timer(Duration::from_millis(250)).await;
            if !owner.is_live() {
                break;
            }
            while let Ok(event) = rx.try_recv() {
                let ws_session = ws_session.clone();
                owner.run(|| dispatch_event(&ws_session, event));
            }
        }
    });
}

#[cfg(not(target_arch = "wasm32"))]
fn connect_tcp_bounded(
    host: &str,
    port: u16,
    alive: &std::sync::atomic::AtomicBool,
) -> std::io::Result<std::net::TcpStream> {
    use std::io::{Error, ErrorKind};
    use std::net::{TcpStream, ToSocketAddrs};
    use std::sync::atomic::Ordering;

    let addrs: Vec<_> = (host, port).to_socket_addrs()?.collect();
    if addrs.is_empty() {
        return Err(Error::new(ErrorKind::NotFound, "no addresses resolved"));
    }
    let mut last_err = Error::new(ErrorKind::TimedOut, "connection timed out");
    for addr in addrs {
        if !alive.load(Ordering::Relaxed) {
            return Err(Error::new(ErrorKind::Interrupted, "cancelled"));
        }
        match TcpStream::connect_timeout(&addr, Duration::from_secs(10)) {
            Ok(tcp) => return Ok(tcp),
            Err(err) => last_err = err,
        }
    }
    Err(last_err)
}

#[cfg(not(target_arch = "wasm32"))]
fn native_loop(
    ws_url: String,
    custom_headers: Vec<(String, String)>,
    alive: std::sync::Arc<std::sync::atomic::AtomicBool>,
    active_tcp: std::sync::Arc<std::sync::Mutex<Option<std::net::TcpStream>>>,
    tx: std::sync::mpsc::Sender<ServerEvent>,
) {
    use std::io::ErrorKind;
    use std::net::Shutdown;
    use std::sync::atomic::Ordering;
    use std::time::Instant;
    use tungstenite::client::IntoClientRequest;
    use tungstenite::http::{HeaderName, HeaderValue};
    use tungstenite::stream::MaybeTlsStream;
    use tungstenite::{Error as WsError, Message};

    // Ensure rustls ring CryptoProvider is installed once for wss:// connections.
    // Note: uses desktop OS roots + WebPKI roots (`rustls-tls-native-roots` / `webpki-roots`);
    // custom private CAs installed only in Android's user trust store are not read without JNI.
    let _ = rustls::crypto::ring::default_provider().install_default();

    let Ok(parsed_url) = url::Url::parse(&ws_url) else {
        return;
    };
    let Some(host) = parsed_url.host_str().map(str::to_owned) else {
        return;
    };
    let Some(port) = parsed_url.port_or_known_default() else {
        return;
    };

    let mut attempt: u32 = 0;
    while alive.load(Ordering::Relaxed) {
        let tcp = match connect_tcp_bounded(&host, port, &alive) {
            Ok(tcp) => tcp,
            Err(_) => {
                if !alive.load(Ordering::Relaxed) {
                    break;
                }
                log::debug!("ws: tcp connect failed (attempt {attempt})");
                let wait = backoff_secs(attempt);
                attempt = attempt.saturating_add(1);
                for _ in 0..(wait * 4) {
                    if !alive.load(Ordering::Relaxed) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(250));
                }
                continue;
            }
        };

        // Bound TLS & HTTP upgrade handshakes and register shutdown handle so account switches
        // abort immediately instead of stalling.
        let _ = tcp.set_nodelay(true);
        let _ = tcp.set_read_timeout(Some(Duration::from_secs(10)));
        let _ = tcp.set_write_timeout(Some(Duration::from_secs(10)));
        if let Ok(handle) = tcp.try_clone()
            && let Ok(mut guard) = active_tcp.lock()
        {
            *guard = Some(handle);
        }
        if !alive.load(Ordering::Relaxed) {
            let _ = tcp.shutdown(Shutdown::Both);
            break;
        }

        let Ok(mut req) = ws_url.as_str().into_client_request() else {
            break;
        };
        for (name, value) in &custom_headers {
            if let (Ok(hname), Ok(hval)) = (
                HeaderName::from_bytes(name.as_bytes()),
                HeaderValue::from_str(value),
            ) {
                req.headers_mut().insert(hname, hval);
            }
        }

        // `client_tls_with_config` performs a single handshake on `tcp` and NEVER follows HTTP
        // redirects, preventing cross-origin or cleartext credential leaks.
        match tungstenite::client_tls_with_config(req, tcp, None, None) {
            Ok((mut socket, _resp)) => {
                attempt = 0;
                log::info!("ws: connected for live sync");
                let timeout = Some(Duration::from_millis(500));
                match socket.get_ref() {
                    MaybeTlsStream::Plain(stream) => {
                        let _ = stream.set_read_timeout(timeout);
                        let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                    }
                    MaybeTlsStream::Rustls(tls) => {
                        let _ = tls.get_ref().set_read_timeout(timeout);
                        let _ = tls.get_ref().set_write_timeout(Some(Duration::from_secs(5)));
                    }
                    _ => {}
                }

                let mut keepalive_interval = Duration::from_secs(DEFAULT_KEEPALIVE_SECS);
                let mut last_keepalive = Instant::now();

                while alive.load(Ordering::Relaxed) {
                    if last_keepalive.elapsed() >= keepalive_interval {
                        if socket.send(Message::Text(KEEPALIVE_PAYLOAD.into())).is_err() {
                            break;
                        }
                        last_keepalive = Instant::now();
                    }
                    match socket.read() {
                        Ok(Message::Text(text)) => {
                            if let Some(event) = parse_ws_message(text.as_str()) {
                                match event {
                                    ServerEvent::KeepAlive => {
                                        if socket.send(Message::Text(KEEPALIVE_PAYLOAD.into())).is_err() {
                                            break;
                                        }
                                        last_keepalive = Instant::now();
                                    }
                                    ServerEvent::ForceKeepAlive(secs) => {
                                        keepalive_interval = Duration::from_secs(keepalive_interval_secs(secs));
                                        if socket.send(Message::Text(KEEPALIVE_PAYLOAD.into())).is_err() {
                                            break;
                                        }
                                        last_keepalive = Instant::now();
                                    }
                                    other => {
                                        if tx.send(other).is_err() {
                                            let _ = socket.close(None);
                                            if let Ok(mut guard) = active_tcp.lock() {
                                                *guard = None;
                                            }
                                            return;
                                        }
                                    }
                                }
                            }
                        }
                        Ok(Message::Ping(payload)) => {
                            let _ = socket.send(Message::Pong(payload));
                        }
                        Ok(Message::Close(_)) => break,
                        Ok(_) => {}
                        Err(WsError::Io(ref io_err))
                            if matches!(io_err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                        Err(_) => break,
                    }
                }
                let _ = socket.close(None);
            }
            Err(_) => {
                log::debug!("ws: handshake failed (attempt {attempt})");
            }
        }

        if let Ok(mut guard) = active_tcp.lock() {
            *guard = None;
        }
        if !alive.load(Ordering::Relaxed) {
            break;
        }
        let wait = backoff_secs(attempt);
        attempt = attempt.saturating_add(1);
        for _ in 0..(wait * 4) {
            if !alive.load(Ordering::Relaxed) {
                return;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }
}

#[cfg(target_arch = "wasm32")]
fn start_web(ws_url: String, ws_session: SyncSession) {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    use futures::StreamExt;
    use wasm_bindgen::JsCast;
    use wasm_bindgen::closure::Closure;

    struct ActiveSocket {
        ws: web_sys::WebSocket,
        _on_open: Closure<dyn FnMut(web_sys::Event)>,
        _on_message: Closure<dyn FnMut(web_sys::MessageEvent)>,
        _on_close: Closure<dyn FnMut(web_sys::CloseEvent)>,
        _on_error: Closure<dyn FnMut(web_sys::ErrorEvent)>,
    }

    impl Drop for ActiveSocket {
        fn drop(&mut self) {
            self.ws.set_onopen(None);
            self.ws.set_onmessage(None);
            self.ws.set_onclose(None);
            self.ws.set_onerror(None);
            let _ = self.ws.close();
        }
    }

    let alive = Rc::new(Cell::new(true));
    let current: Rc<RefCell<Option<ActiveSocket>>> = Rc::new(RefCell::new(None));
    let closed_flag = Rc::new(Cell::new(false));
    let keepalive_secs = Rc::new(Cell::new(DEFAULT_KEEPALIVE_SECS));
    let last_sent_ms = Rc::new(Cell::new(0.0_f64));

    {
        let alive = alive.clone();
        let current = current.clone();
        cleanup(move || {
            alive.set(false);
            current.borrow_mut().take();
        });
    }

    let owner = Owner::current();
    spawn(async move {
        let mut attempt: u32 = 0;
        while alive.get() && owner.is_live() {
            closed_flag.set(false);
            keepalive_secs.set(DEFAULT_KEEPALIVE_SECS);
            last_sent_ms.set(nsh_core::time::unix_ms());
            let Ok(ws) = web_sys::WebSocket::new(&ws_url) else {
                let wait = backoff_secs(attempt);
                attempt = attempt.saturating_add(1);
                timer(Duration::from_secs(wait)).await;
                continue;
            };

            let opened = Rc::new(Cell::new(false));
            let opened_cb = opened.clone();
            let sent_open = last_sent_ms.clone();
            let on_open = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
                opened_cb.set(true);
                sent_open.set(nsh_core::time::unix_ms());
            });

            let (tx, mut rx) = futures::channel::mpsc::unbounded::<ServerEvent>();
            let ws_msg = ws.clone();
            let ka_msg = keepalive_secs.clone();
            let sent_msg = last_sent_ms.clone();
            let on_message = Closure::<dyn FnMut(web_sys::MessageEvent)>::new(move |event: web_sys::MessageEvent| {
                let Some(text) = event.data().as_string() else {
                    return;
                };
                if let Some(parsed) = parse_ws_message(&text) {
                    match parsed {
                        ServerEvent::KeepAlive => {
                            if ws_msg.send_with_str(KEEPALIVE_PAYLOAD).is_ok() {
                                sent_msg.set(nsh_core::time::unix_ms());
                            }
                        }
                        ServerEvent::ForceKeepAlive(secs) => {
                            ka_msg.set(keepalive_interval_secs(secs));
                            if ws_msg.send_with_str(KEEPALIVE_PAYLOAD).is_ok() {
                                sent_msg.set(nsh_core::time::unix_ms());
                            }
                        }
                        other => {
                            // Never touch `nsh_core` reactive signals directly inside a
                            // browser JS callback (where the reactive runtime TLS is unset);
                            // forward into the `spawn` loop running on the NSH runtime.
                            let _ = tx.unbounded_send(other);
                        }
                    }
                }
            });

            let closed_cb = closed_flag.clone();
            let on_close = Closure::<dyn FnMut(web_sys::CloseEvent)>::new(move |_| {
                closed_cb.set(true);
            });

            let err_cb = closed_flag.clone();
            let on_error = Closure::<dyn FnMut(web_sys::ErrorEvent)>::new(move |_| {
                err_cb.set(true);
            });

            ws.set_onopen(Some(on_open.as_ref().unchecked_ref()));
            ws.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
            ws.set_onclose(Some(on_close.as_ref().unchecked_ref()));
            ws.set_onerror(Some(on_error.as_ref().unchecked_ref()));

            *current.borrow_mut() = Some(ActiveSocket {
                ws: ws.clone(),
                _on_open: on_open,
                _on_message: on_message,
                _on_close: on_close,
                _on_error: on_error,
            });

            while alive.get() && owner.is_live() && !closed_flag.get() {
                let tick = timer(Duration::from_secs(1));
                futures::pin_mut!(tick);
                let next_ev = rx.next();
                futures::pin_mut!(next_ev);
                match futures::future::select(next_ev, tick).await {
                    futures::future::Either::Left((Some(ev), _)) => {
                        if alive.get() && owner.is_live() {
                            owner.run(|| dispatch_event(&ws_session, ev));
                        }
                        while let Ok(ev) = rx.try_recv() {
                            if alive.get() && owner.is_live() {
                                owner.run(|| dispatch_event(&ws_session, ev));
                            }
                        }
                    }
                    futures::future::Either::Left((None, _)) => {
                        closed_flag.set(true);
                    }
                    futures::future::Either::Right(_) => {}
                }
                if opened.get() {
                    attempt = 0;
                    let elapsed_ms = (nsh_core::time::unix_ms() - last_sent_ms.get()).max(0.0);
                    if elapsed_ms >= (keepalive_secs.get() as f64) * 1000.0
                        && ws.ready_state() == web_sys::WebSocket::OPEN
                    {
                        if ws.send_with_str(KEEPALIVE_PAYLOAD).is_ok() {
                            last_sent_ms.set(nsh_core::time::unix_ms());
                        }
                    }
                }
            }

            current.borrow_mut().take();
            if !alive.get() || !owner.is_live() {
                break;
            }
            let wait = backoff_secs(attempt);
            attempt = attempt.saturating_add(1);
            timer(Duration::from_secs(wait)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_ws_url_converts_scheme_preserves_path_and_encodes_query() {
        assert_eq!(
            build_ws_url("http://192.168.1.10:8096", "tok 123", "dev/1").as_deref(),
            Some("ws://192.168.1.10:8096/socket?api_key=tok+123&deviceId=dev%2F1")
        );
        assert_eq!(
            build_ws_url("https://media.example.com/remux/", "abc", "tv-1").as_deref(),
            Some("wss://media.example.com/remux/socket?api_key=abc&deviceId=tv-1")
        );
        assert_eq!(build_ws_url("ftp://media.example.com", "abc", "tv-1"), None);
        assert_eq!(build_ws_url("https://media.example.com", "", "tv-1"), None);
        assert_eq!(build_ws_url("https://media.example.com", "abc", "   "), None);
        assert_eq!(build_ws_url("not a url", "abc", "tv-1"), None);
    }

    #[test]
    fn parse_ws_message_handles_all_event_types_and_rejects_invalid() {
        assert_eq!(
            parse_ws_message(r#"{"MessageType":"KeepAlive"}"#),
            Some(ServerEvent::KeepAlive)
        );
        assert_eq!(
            parse_ws_message(r#"{"MessageType":"ForceKeepAlive","Data":60}"#),
            Some(ServerEvent::ForceKeepAlive(60))
        );

        let id1 = Uuid::new_v4();
        let id2 = Uuid::new_v4();
        let id3 = Uuid::new_v4();
        let user_data_json = format!(
            r#"{{"MessageType":"UserDataChanged","Data":{{"UserDataList":[{{"ItemId":"{id1}"}},{{"ItemId":"bad-uuid"}},{{"ItemId":"{id1}"}},{{"ItemId":"{id2}"}}]}}}}"#
        );
        assert_eq!(
            parse_ws_message(&user_data_json),
            Some(ServerEvent::UserDataChanged(vec![id1, id2]))
        );

        let library_json = format!(
            r#"{{"MessageType":"LibraryChanged","Data":{{"ItemsAdded":["{id1}"],"ItemsUpdated":["{id2}","{id1}"],"ItemsRemoved":["{id3}"]}}}}"#
        );
        assert_eq!(
            parse_ws_message(&library_json),
            Some(ServerEvent::LibraryChanged(vec![id1, id2, id3]))
        );

        assert_eq!(parse_ws_message("not json"), None);
        assert_eq!(parse_ws_message(r#"{"MessageType":"Sessions"}"#), None);
        assert_eq!(parse_ws_message(r#"{"MessageType":"ForceKeepAlive"}"#), None);
    }

    #[test]
    fn parse_ws_message_parses_sync_play_commands_and_group_updates() {
        let expected_when = sync_room::parse_rfc3339_ms("2026-12-15T12:00:00.000Z");
        assert_eq!(
            parse_ws_message(
                r#"{"MessageType":"SyncPlayCommand","Data":{"GroupId":"g-1","Command":"Unpause","PositionTicks":125000000,"When":"2026-12-15T12:00:00.000Z"}}"#
            ),
            Some(ServerEvent::SyncPlayCommand(SyncCommand::Play {
                group_id: Some("g-1".into()),
                position_ms: Some(12_500.0),
                when_ms: expected_when,
            }))
        );
        assert_eq!(
            parse_ws_message(r#"{"MessageType":"SyncPlayCommand","Data":{"GroupId":"g-1","Command":"Play"}}"#),
            Some(ServerEvent::SyncPlayCommand(SyncCommand::Play {
                group_id: Some("g-1".into()),
                position_ms: None,
                when_ms: None,
            }))
        );
        assert_eq!(
            parse_ws_message(
                r#"{"MessageType":"SyncPlayCommand","Data":{"GroupId":"g-1","Command":"Pause","PositionTicks":50000000}}"#
            ),
            Some(ServerEvent::SyncPlayCommand(SyncCommand::Pause {
                group_id: Some("g-1".into()),
                position_ms: Some(5_000.0),
                when_ms: None,
            }))
        );
        assert_eq!(
            parse_ws_message(
                r#"{"MessageType":"SyncPlayCommand","Data":{"GroupId":"g-1","Command":"Seek","PositionTicks":300000000}}"#
            ),
            Some(ServerEvent::SyncPlayCommand(SyncCommand::Seek {
                group_id: Some("g-1".into()),
                position_ms: 30_000.0,
                when_ms: None,
            }))
        );
        assert_eq!(
            parse_ws_message(r#"{"MessageType":"SyncPlayCommand","Data":{"GroupId":"g-1","Command":"Seek"}}"#),
            None
        );
        assert_eq!(
            parse_ws_message(r#"{"MessageType":"SyncPlayCommand","Data":{"GroupId":"g-1","Command":"Stop"}}"#),
            Some(ServerEvent::SyncPlayCommand(SyncCommand::Stop {
                group_id: Some("g-1".into()),
            }))
        );

        let joined = r#"{"MessageType":"SyncPlayGroupUpdate","Data":{"GroupId":"g-1","Type":"GroupJoined","Data":{"GroupId":"g-1","GroupName":"Movie Night","Participants":["Alice","Bob"],"State":"Playing"}}}"#;
        assert_eq!(
            parse_ws_message(joined),
            Some(ServerEvent::SyncPlayGroupUpdate(SyncGroupUpdate::GroupJoined(
                sync_room::SyncGroup {
                    id: "g-1".into(),
                    name: "Movie Night".into(),
                    participants: vec!["Alice".into(), "Bob".into()],
                    state: "Playing".into(),
                    playlist_item_id: None,
                }
            )))
        );
        assert_eq!(
            parse_ws_message(
                r#"{"MessageType":"SyncPlayGroupUpdate","Data":{"GroupId":"g-1","Type":"UserJoined","Data":"Carol"}}"#
            ),
            Some(ServerEvent::SyncPlayGroupUpdate(SyncGroupUpdate::UserJoined {
                group_id: Some("g-1".into()),
                user: "Carol".into(),
            }))
        );
        assert_eq!(
            parse_ws_message(
                r#"{"MessageType":"SyncPlayGroupUpdate","Data":{"GroupId":"g-1","Type":"UserLeft","Data":"Bob"}}"#
            ),
            Some(ServerEvent::SyncPlayGroupUpdate(SyncGroupUpdate::UserLeft {
                group_id: Some("g-1".into()),
                user: "Bob".into(),
            }))
        );
        assert_eq!(
            parse_ws_message(
                r#"{"MessageType":"SyncPlayGroupUpdate","Data":{"GroupId":"g-1","Type":"GroupLeft"}}"#
            ),
            Some(ServerEvent::SyncPlayGroupUpdate(SyncGroupUpdate::GroupLeft {
                group_id: Some("g-1".into()),
            }))
        );
        assert_eq!(
            parse_ws_message(
                r#"{"MessageType":"SyncPlayGroupUpdate","Data":{"GroupId":"g-1","Type":"StateUpdate","Data":{"State":"Paused"}}}"#
            ),
            Some(ServerEvent::SyncPlayGroupUpdate(
                SyncGroupUpdate::StateUpdate {
                    group_id: Some("g-1".into()),
                    state: "Paused".into(),
                }
            ))
        );
        let play_queue = r#"{"MessageType":"SyncPlayGroupUpdate","Data":{"GroupId":"g-1","Type":"PlayQueue","Data":{"PlayingItemIndex":1,"StartPositionTicks":450000000,"Playlist":[{"PlaylistItemId":"pl-0"},{"PlaylistItemId":"pl-1"}]}}}"#;
        assert_eq!(
            parse_ws_message(play_queue),
            Some(ServerEvent::SyncPlayGroupUpdate(
                SyncGroupUpdate::PlayQueue {
                    group_id: Some("g-1".into()),
                    playlist_item_id: Some("pl-1".into()),
                    position_ms: Some(45_000.0),
                }
            ))
        );
    }

    #[test]
    fn backoff_secs_grows_exponentially_and_caps_at_30() {
        assert_eq!(backoff_secs(0), 2);
        assert_eq!(backoff_secs(1), 4);
        assert_eq!(backoff_secs(2), 8);
        assert_eq!(backoff_secs(3), 16);
        assert_eq!(backoff_secs(4), 30);
        assert_eq!(backoff_secs(10), 30);
        assert_eq!(backoff_secs(u32::MAX), 30);
    }

    #[test]
    fn keepalive_interval_uses_half_server_timeout_with_5s_floor() {
        assert_eq!(keepalive_interval_secs(0), 5);
        assert_eq!(keepalive_interval_secs(4), 5);
        assert_eq!(keepalive_interval_secs(10), 5);
        assert_eq!(keepalive_interval_secs(30), 15);
        assert_eq!(keepalive_interval_secs(60), 30);
        assert_eq!(keepalive_interval_secs(120), 60);
    }
}
