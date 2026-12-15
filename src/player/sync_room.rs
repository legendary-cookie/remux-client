//! Watch Together / SyncPlay engine, session-bound room state, and drift projection.
//!
//! Works live against Jellyfin 10.9+ SyncPlay (`/SyncPlay/*` + WebSocket `SyncPlayCommand` /
//! `SyncPlayGroupUpdate`) and degrades gracefully on Remux servers without SyncPlay enabled.

use std::sync::atomic::{AtomicU64, Ordering};

use nsh_core::prelude::*;
use serde_json::Value;
use uuid::Uuid;

/// Drift within ±750 ms is considered in sync (no rate adjustment or seek).
pub const DEADBAND_MS: f64 = 750.0;
/// Drift beyond ±2500 ms triggers an immediate hard seek; between 750 ms and 2500 ms nudges rate ±5%.
pub const HARD_SEEK_THRESHOLD_MS: f64 = 2500.0;
/// User-facing notice shown when a server returns 404/405/501 for SyncPlay endpoints.
pub const SYNC_PLAY_UNAVAILABLE_MSG: &str = "This server does not have Watch Together enabled yet.";
/// Bounds `When`-based clock projection so skewed clocks cannot jump playback arbitrarily far.
const MAX_WHEN_FUTURE_MS: f64 = 10_000.0;
const MAX_WHEN_ELAPSED_MS: f64 = 30_000.0;

static SESSION_GEN: AtomicU64 = AtomicU64::new(1);

/// Monotonic generation identifying the active authenticated session so stale WebSocket frames
/// from a prior account or server connection can never mutate the new session's SyncPlay state.
pub fn current_session_gen() -> u64 {
    SESSION_GEN.load(Ordering::SeqCst)
}

/// Advances the session generation (called on account switch, sign out, and shell cleanup).
pub fn advance_session_gen() -> u64 {
    SESSION_GEN.fetch_add(1, Ordering::SeqCst) + 1
}

/// Normalizes a server base URL to `"scheme://host:port/trimmed-path"` (lowercased scheme & host,
/// explicit effective port) for strict session binding.
pub fn normalize_base_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Ok(parsed) = url::Url::parse(trimmed)
        && let Some(origin) = crate::sdks::normalize_origin(parsed.as_str())
    {
        let path = parsed.path().trim_end_matches('/');
        if path.is_empty() {
            return origin;
        }
        return format!("{origin}{path}");
    }
    trimmed.trim_end_matches('/').to_ascii_lowercase()
}

/// Session identity captured when a WebSocket or player binds to SyncPlay.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncSession {
    pub session_gen: u64,
    pub base_url: String,
    pub user_id: Uuid,
}

impl SyncSession {
    pub fn new(session_gen: u64, server_address: &str, user_id: Uuid) -> Self {
        Self {
            session_gen,
            base_url: normalize_base_url(server_address),
            user_id,
        }
    }

    pub fn for_current(server_address: &str, user_id: Uuid) -> Self {
        Self::new(current_session_gen(), server_address, user_id)
    }

    pub fn matches_account(&self, server_address: &str, user_id: Uuid) -> bool {
        self.user_id == user_id && self.base_url == normalize_base_url(server_address)
    }
}

/// Corrective playback action computed from local vs target room position.
#[derive(Clone, Debug, PartialEq)]
pub enum DriftAction {
    InSync,
    NudgeRate(f64),
    HardSeek(f64),
}

/// Computes how local playback at `local_ms` should converge toward `target_ms` at `base_rate`:
/// - `|target - local| <= DEADBAND_MS` -> [`DriftAction::InSync`]
/// - `DEADBAND_MS < |target - local| <= HARD_SEEK_THRESHOLD_MS` -> [`DriftAction::NudgeRate`] (`1.05×` if behind, `0.95×` if ahead)
/// - `|target - local| > HARD_SEEK_THRESHOLD_MS` -> [`DriftAction::HardSeek`] to `target_ms.max(0.0)`
pub fn compute_drift_action(local_ms: f64, target_ms: f64, base_rate: f64) -> DriftAction {
    if !local_ms.is_finite() || !target_ms.is_finite() || !base_rate.is_finite() || base_rate <= 0.0 {
        return DriftAction::InSync;
    }
    let target = target_ms.max(0.0);
    let local = local_ms.max(0.0);
    let diff = target - local;
    let abs_diff = diff.abs();
    if abs_diff <= DEADBAND_MS {
        DriftAction::InSync
    } else if abs_diff <= HARD_SEEK_THRESHOLD_MS {
        let factor = if diff > 0.0 { 1.05 } else { 0.95 };
        DriftAction::NudgeRate(base_rate * factor)
    } else {
        DriftAction::HardSeek(target)
    }
}

/// Parses an ISO-8601 / RFC 3339 server timestamp (`When`) into Unix epoch milliseconds.
pub fn parse_rfc3339_ms(raw: &str) -> Option<f64> {
    chrono::DateTime::parse_from_rfc3339(raw.trim())
        .ok()
        .map(|dt| dt.timestamp_millis() as f64)
}

/// Projects `position_ms` forward (or backward if scheduled slightly in the future) by
/// `(now_ms - when_ms) * rate` when `is_playing` is true; leaves `position_ms` unchanged when
/// paused or `when_ms` is absent.
pub fn projected_target_ms(
    position_ms: f64,
    when_ms: Option<f64>,
    now_ms: f64,
    rate: f64,
    is_playing: bool,
) -> f64 {
    if !position_ms.is_finite() {
        return 0.0;
    }
    let base = position_ms.max(0.0);
    if !is_playing || !now_ms.is_finite() || !rate.is_finite() || rate <= 0.0 {
        return base;
    }
    let Some(when) = when_ms.filter(|w| w.is_finite()) else {
        return base;
    };
    let delta = (now_ms - when).clamp(-MAX_WHEN_FUTURE_MS, MAX_WHEN_ELAPSED_MS);
    (base + delta * rate).max(0.0)
}

/// Sanitizes a Watch Together room name: trims whitespace, requires 1..=48 characters, and rejects
/// any control characters.
pub fn sanitize_room_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let len = trimmed.chars().count();
    if len == 0 || len > 48 {
        return None;
    }
    if trimmed.chars().any(char::is_control) {
        return None;
    }
    Some(trimmed.to_owned())
}

/// A Watch Together / SyncPlay group reported by the server.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncGroup {
    pub id: String,
    pub name: String,
    pub participants: Vec<String>,
    pub state: String,
    pub playlist_item_id: Option<String>,
}

/// A playback control command received from a SyncPlay room.
#[derive(Clone, Debug, PartialEq)]
pub enum SyncCommand {
    Play {
        group_id: Option<String>,
        position_ms: Option<f64>,
        when_ms: Option<f64>,
    },
    Pause {
        group_id: Option<String>,
        position_ms: Option<f64>,
        when_ms: Option<f64>,
    },
    Seek {
        group_id: Option<String>,
        position_ms: f64,
        when_ms: Option<f64>,
    },
    Stop {
        group_id: Option<String>,
    },
}

impl SyncCommand {
    pub fn group_id(&self) -> Option<&str> {
        match self {
            Self::Play { group_id, .. }
            | Self::Pause { group_id, .. }
            | Self::Seek { group_id, .. }
            | Self::Stop { group_id } => group_id.as_deref(),
        }
    }
}

/// A room membership, queue, or state update received via WebSocket `SyncPlayGroupUpdate`.
#[derive(Clone, Debug, PartialEq)]
pub enum SyncGroupUpdate {
    GroupJoined(SyncGroup),
    UserJoined {
        group_id: Option<String>,
        user: String,
    },
    UserLeft {
        group_id: Option<String>,
        user: String,
    },
    GroupLeft {
        group_id: Option<String>,
    },
    StateUpdate {
        group_id: Option<String>,
        state: String,
    },
    PlayQueue {
        group_id: Option<String>,
        playlist_item_id: Option<String>,
        position_ms: Option<f64>,
    },
}

/// Re-entrancy guard while synchronously applying a remote [`SyncCommand`] so no re-entrant
/// callback can ever re-broadcast a remote command, without dropping genuine user clicks afterward.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RemoteApplyGuard {
    depth: u32,
}

impl RemoteApplyGuard {
    pub fn enter(&mut self) {
        self.depth = self.depth.saturating_add(1);
    }

    pub fn leave(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    pub fn is_applying_remote(&self) -> bool {
        self.depth > 0
    }
}

/// Parses one SyncPlay group JSON object (accepts PascalCase Jellyfin DTOs or camelCase).
pub fn parse_sync_group_json(value: &Value, fallback_id: Option<&str>) -> Option<SyncGroup> {
    let obj = value.as_object()?;
    let id = obj
        .get("GroupId")
        .or_else(|| obj.get("groupId"))
        .or_else(|| obj.get("Id"))
        .or_else(|| obj.get("id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| fallback_id.map(str::trim).filter(|s| !s.is_empty()))?
        .to_owned();
    let name = obj
        .get("GroupName")
        .or_else(|| obj.get("groupName"))
        .or_else(|| obj.get("Name"))
        .or_else(|| obj.get("name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Watch Together")
        .to_owned();
    let participants = obj
        .get("Participants")
        .or_else(|| obj.get("participants"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| {
                    v.as_str()
                        .or_else(|| v.get("Username").and_then(Value::as_str))
                        .or_else(|| v.get("Name").and_then(Value::as_str))
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                })
                .collect()
        })
        .unwrap_or_default();
    let state = obj
        .get("State")
        .or_else(|| obj.get("state"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("Idle")
        .to_owned();
    Some(SyncGroup {
        id,
        name,
        participants,
        state,
        playlist_item_id: None,
    })
}

/// Parses a JSON array of SyncPlay groups (`GET /SyncPlay/List`).
pub fn parse_sync_groups_json(value: &Value) -> Vec<SyncGroup> {
    let Some(arr) = value.as_array() else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|entry| parse_sync_group_json(entry, None))
        .collect()
}

#[derive(Clone, PartialEq, Eq)]
struct ActiveRoomEntry {
    session: SyncSession,
    group: SyncGroup,
}

#[derive(Clone, Default, PartialEq, Eq)]
struct RoomState(Option<ActiveRoomEntry>);

#[derive(Clone, Default, PartialEq)]
struct PendingSyncCommand {
    seq: u64,
    command: Option<SyncCommand>,
}

#[derive(Clone, Default, PartialEq)]
struct PendingQueueEvent {
    seq: u64,
    playlist_item_id: Option<String>,
    position_ms: Option<f64>,
}

/// Pure validation helper: returns true iff `event_session` matches the active `expected_gen` and
/// `active` room entry, and `event_group_id` matches the joined `active.group.id`.
fn matches_active_room(
    active: Option<&ActiveRoomEntry>,
    event_session: &SyncSession,
    expected_gen: u64,
    event_group_id: Option<&str>,
) -> bool {
    if event_session.session_gen != expected_gen {
        return false;
    }
    let Some(entry) = active else {
        return false;
    };
    entry.session == *event_session && event_group_id == Some(entry.group.id.as_str())
}

/// Pure state transition for [`SyncGroupUpdate`], validating `session_gen`, `(base_url, user_id)`,
/// and `GroupId`. Returns `(accepted, optional_play_queue_event)`.
fn apply_group_update_inner(
    slot: &mut Option<ActiveRoomEntry>,
    event_session: &SyncSession,
    expected_gen: u64,
    update: SyncGroupUpdate,
) -> (bool, Option<(Option<String>, Option<f64>)>) {
    if event_session.session_gen != expected_gen {
        return (false, None);
    }
    match update {
        SyncGroupUpdate::GroupJoined(group) => {
            *slot = Some(ActiveRoomEntry {
                session: event_session.clone(),
                group,
            });
            (true, None)
        }
        SyncGroupUpdate::GroupLeft { group_id } => {
            if !matches_active_room(slot.as_ref(), event_session, expected_gen, group_id.as_deref()) {
                return (false, None);
            }
            *slot = None;
            (true, None)
        }
        SyncGroupUpdate::UserJoined { group_id, user } => {
            if !matches_active_room(slot.as_ref(), event_session, expected_gen, group_id.as_deref()) {
                return (false, None);
            }
            if let Some(entry) = slot.as_mut()
                && !user.is_empty()
                && !entry.group.participants.iter().any(|p| p == &user)
            {
                entry.group.participants.push(user);
            }
            (true, None)
        }
        SyncGroupUpdate::UserLeft { group_id, user } => {
            if !matches_active_room(slot.as_ref(), event_session, expected_gen, group_id.as_deref()) {
                return (false, None);
            }
            if let Some(entry) = slot.as_mut() {
                entry.group.participants.retain(|p| p != &user);
            }
            (true, None)
        }
        SyncGroupUpdate::StateUpdate { group_id, state } => {
            if !matches_active_room(slot.as_ref(), event_session, expected_gen, group_id.as_deref()) {
                return (false, None);
            }
            if let Some(entry) = slot.as_mut() {
                entry.group.state = state;
            }
            (true, None)
        }
        SyncGroupUpdate::PlayQueue {
            group_id,
            playlist_item_id,
            position_ms,
        } => {
            if !matches_active_room(slot.as_ref(), event_session, expected_gen, group_id.as_deref()) {
                return (false, None);
            }
            if let Some(entry) = slot.as_mut()
                && playlist_item_id.is_some()
            {
                entry.group.playlist_item_id = playlist_item_id.clone();
            }
            (true, Some((playlist_item_id, position_ms)))
        }
    }
}

/// Returns the active SyncPlay room for `(server_address, user_id)` in the current session (tracked).
pub fn active_room(server_address: &str, user_id: Uuid) -> Option<SyncGroup> {
    let expected = SyncSession::for_current(server_address, user_id);
    global::<RoomState>().with(|state| {
        state
            .0
            .as_ref()
            .filter(|entry| entry.session == expected)
            .map(|entry| entry.group.clone())
    })
}

/// Returns the active SyncPlay room for `(server_address, user_id)` in the current session (untracked).
pub fn active_room_untracked(server_address: &str, user_id: Uuid) -> Option<SyncGroup> {
    let expected = SyncSession::for_current(server_address, user_id);
    global::<RoomState>().with_untracked(|state| {
        state
            .0
            .as_ref()
            .filter(|entry| entry.session == expected)
            .map(|entry| entry.group.clone())
    })
}

/// Sets the active SyncPlay room bound to the current session `(session_gen, base_url, user_id)`.
pub fn set_active_room(server_address: &str, user_id: Uuid, group: SyncGroup) {
    let session = SyncSession::for_current(server_address, user_id);
    global::<RoomState>().set(RoomState(Some(ActiveRoomEntry { session, group })));
}

/// Clears the active SyncPlay room and pending command/queue state, optionally advancing the
/// session generation (when signing out, switching accounts, or unmounting the shell).
pub fn clear_active_room() {
    global::<RoomState>().set(RoomState(None));
    global::<PendingSyncCommand>().update(|pending| {
        pending.seq = pending.seq.wrapping_add(1);
        pending.command = None;
    });
    global::<PendingQueueEvent>().update(|pending| {
        pending.seq = pending.seq.wrapping_add(1);
        pending.playlist_item_id = None;
        pending.position_ms = None;
    });
}

/// Clears SyncPlay state and advances the session generation so in-flight WebSocket frames from
/// the old session are permanently dropped.
pub fn reset_for_session_change() {
    advance_session_gen();
    clear_active_room();
}

/// Applies an incoming WebSocket [`SyncGroupUpdate`] strictly bound to `session` and `GroupId`.
pub fn apply_group_update(session: &SyncSession, update: SyncGroupUpdate) -> bool {
    let expected_gen = current_session_gen();
    let mut accepted = false;
    let mut queue_event = None;
    global::<RoomState>().update(|state| {
        let (ok, pq) = apply_group_update_inner(&mut state.0, session, expected_gen, update);
        accepted = ok;
        queue_event = pq;
    });
    if let Some((playlist_item_id, position_ms)) = queue_event {
        global::<PendingQueueEvent>().update(|pending| {
            pending.seq = pending.seq.wrapping_add(1);
            pending.playlist_item_id = playlist_item_id;
            pending.position_ms = position_ms;
        });
    }
    accepted
}

/// Publishes an incoming WebSocket [`SyncCommand`] ONLY when `session` matches the current
/// session and `command.group_id()` matches the active room's `GroupId`.
pub fn apply_command(session: &SyncSession, command: SyncCommand) -> bool {
    let expected_gen = current_session_gen();
    let ok = global::<RoomState>().with_untracked(|state| {
        matches_active_room(state.0.as_ref(), session, expected_gen, command.group_id())
    });
    if !ok {
        return false;
    }
    global::<PendingSyncCommand>().update(|pending| {
        pending.seq = pending.seq.wrapping_add(1);
        pending.command = Some(command);
    });
    true
}

/// Reads the latest incoming `(sequence, Option<SyncCommand>)` (tracked).
pub fn latest_command() -> (u64, Option<SyncCommand>) {
    global::<PendingSyncCommand>().with(|pending| (pending.seq, pending.command.clone()))
}

/// Reads the current command sequence number (untracked) so newly mounted players ignore prior commands.
pub fn latest_command_seq_untracked() -> u64 {
    global::<PendingSyncCommand>().with_untracked(|pending| pending.seq)
}

/// Reads the latest incoming `PlayQueue` event `(sequence, playlist_item_id, position_ms)` (tracked).
pub fn latest_queue_event() -> (u64, Option<String>, Option<f64>) {
    global::<PendingQueueEvent>().with(|pending| {
        (
            pending.seq,
            pending.playlist_item_id.clone(),
            pending.position_ms,
        )
    })
}

/// Reads the current `PlayQueue` event sequence number (untracked).
pub fn latest_queue_seq_untracked() -> u64 {
    global::<PendingQueueEvent>().with_untracked(|pending| pending.seq)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_drift_action_handles_deadband_nudge_and_hard_seek() {
        // Within ±750 ms deadband -> InSync.
        assert_eq!(compute_drift_action(10_000.0, 10_000.0, 1.0), DriftAction::InSync);
        assert_eq!(compute_drift_action(10_000.0, 10_750.0, 1.0), DriftAction::InSync);
        assert_eq!(compute_drift_action(10_750.0, 10_000.0, 1.0), DriftAction::InSync);

        // Local behind target by 751..=2500 ms -> speed up to 1.05 * base_rate.
        match compute_drift_action(10_000.0, 11_500.0, 1.0) {
            DriftAction::NudgeRate(r) => assert!((r - 1.05).abs() < 1e-6, "got {r}"),
            other => panic!("expected NudgeRate(1.05), got {other:?}"),
        }
        match compute_drift_action(10_000.0, 12_500.0, 1.5) {
            DriftAction::NudgeRate(r) => assert!((r - 1.575).abs() < 1e-6, "got {r}"),
            other => panic!("expected NudgeRate(1.575), got {other:?}"),
        }

        // Local ahead of target by 751..=2500 ms -> slow down to 0.95 * base_rate.
        match compute_drift_action(12_000.0, 10_500.0, 1.0) {
            DriftAction::NudgeRate(r) => assert!((r - 0.95).abs() < 1e-6, "got {r}"),
            other => panic!("expected NudgeRate(0.95), got {other:?}"),
        }

        // Drift > 2500 ms -> HardSeek to clamped target_ms.
        assert_eq!(
            compute_drift_action(10_000.0, 15_000.0, 1.0),
            DriftAction::HardSeek(15_000.0)
        );
        assert_eq!(
            compute_drift_action(15_000.0, 10_000.0, 1.0),
            DriftAction::HardSeek(10_000.0)
        );

        // Non-finite or non-positive rate -> InSync.
        assert_eq!(compute_drift_action(f64::NAN, 10_000.0, 1.0), DriftAction::InSync);
        assert_eq!(compute_drift_action(10_000.0, f64::INFINITY, 1.0), DriftAction::InSync);
        assert_eq!(compute_drift_action(10_000.0, 20_000.0, 0.0), DriftAction::InSync);
    }

    #[test]
    fn projected_target_ms_advances_when_playing_and_holds_when_paused() {
        let when_ms = parse_rfc3339_ms("2026-12-15T12:00:00.000Z").unwrap();
        let now_ms = parse_rfc3339_ms("2026-12-15T12:00:02.000Z").unwrap();

        // Playing at 1.0x after 2000ms network delay advances target by +2000ms.
        assert!((projected_target_ms(10_000.0, Some(when_ms), now_ms, 1.0, true) - 12_000.0).abs() < 1e-6);
        // Playing at 1.5x advances by +3000ms.
        assert!((projected_target_ms(10_000.0, Some(when_ms), now_ms, 1.5, true) - 13_000.0).abs() < 1e-6);
        // Paused does NOT advance target.
        assert!((projected_target_ms(10_000.0, Some(when_ms), now_ms, 1.0, false) - 10_000.0).abs() < 1e-6);
        // Missing When does NOT advance target.
        assert!((projected_target_ms(10_000.0, None, now_ms, 1.0, true) - 10_000.0).abs() < 1e-6);
        // Future scheduled When (500ms ahead) subtracts 500ms cleanly.
        let future_when = now_ms + 500.0;
        assert!((projected_target_ms(10_000.0, Some(future_when), now_ms, 1.0, true) - 9_500.0).abs() < 1e-6);
        // Invalid timestamp returns None.
        assert_eq!(parse_rfc3339_ms("not-a-timestamp"), None);
    }

    #[test]
    fn sanitize_room_name_trims_bounds_length_and_rejects_control_chars() {
        assert_eq!(sanitize_room_name("  Friday Movie Night  ").as_deref(), Some("Friday Movie Night"));
        assert_eq!(sanitize_room_name("A").as_deref(), Some("A"));
        assert_eq!(sanitize_room_name(&"x".repeat(48)).as_deref(), Some("x".repeat(48).as_str()));

        // Rejects empty, whitespace-only, > 48 chars, and control characters.
        assert_eq!(sanitize_room_name(""), None);
        assert_eq!(sanitize_room_name("   \t  "), None);
        assert_eq!(sanitize_room_name(&"x".repeat(49)), None);
        assert_eq!(sanitize_room_name("Movie\nNight"), None);
        assert_eq!(sanitize_room_name("Room\r\nBad"), None);
        assert_eq!(sanitize_room_name("Room\0Null"), None);
    }

    #[test]
    fn stale_session_and_wrong_group_id_events_are_rejected() {
        let user_a = Uuid::new_v4();
        let user_b = Uuid::new_v4();
        let sess_active = SyncSession::new(5, "https://media.example", user_a);
        let sess_stale_gen = SyncSession::new(4, "https://media.example", user_a);
        let sess_other_user = SyncSession::new(5, "https://media.example", user_b);
        let sess_other_origin = SyncSession::new(5, "https://other.example", user_a);

        let mut slot = None;
        let group = SyncGroup {
            id: "grp-1".into(),
            name: "Movie Night".into(),
            participants: vec!["Alice".into()],
            state: "Waiting".into(),
            playlist_item_id: None,
        };

        // Stale generation GroupJoined is rejected.
        let (ok, _) = apply_group_update_inner(
            &mut slot,
            &sess_stale_gen,
            5,
            SyncGroupUpdate::GroupJoined(group.clone()),
        );
        assert!(!ok);
        assert!(slot.is_none());

        // Active session GroupJoined is accepted.
        let (ok, _) = apply_group_update_inner(
            &mut slot,
            &sess_active,
            5,
            SyncGroupUpdate::GroupJoined(group),
        );
        assert!(ok);
        assert!(slot.is_some());

        // Wrong GroupId UserJoined / PlayQueue / GroupLeft are rejected.
        let (ok, _) = apply_group_update_inner(
            &mut slot,
            &sess_active,
            5,
            SyncGroupUpdate::UserJoined {
                group_id: Some("grp-other".into()),
                user: "Eve".into(),
            },
        );
        assert!(!ok);
        assert_eq!(slot.as_ref().unwrap().group.participants, vec!["Alice"]);

        let (ok, _) = apply_group_update_inner(
            &mut slot,
            &sess_active,
            5,
            SyncGroupUpdate::GroupLeft {
                group_id: Some("grp-other".into()),
            },
        );
        assert!(!ok);
        assert!(slot.is_some());

        // Other user or other origin cannot mutate or command the room.
        assert!(!matches_active_room(slot.as_ref(), &sess_other_user, 5, Some("grp-1")));
        assert!(!matches_active_room(slot.as_ref(), &sess_other_origin, 5, Some("grp-1")));
        assert!(!matches_active_room(slot.as_ref(), &sess_stale_gen, 5, Some("grp-1")));
        assert!(!matches_active_room(slot.as_ref(), &sess_active, 5, Some("grp-other")));
        assert!(!matches_active_room(slot.as_ref(), &sess_active, 5, None));

        // Matching session + matching GroupId succeeds for PlayQueue and commands.
        assert!(matches_active_room(slot.as_ref(), &sess_active, 5, Some("grp-1")));
        let (ok, pq) = apply_group_update_inner(
            &mut slot,
            &sess_active,
            5,
            SyncGroupUpdate::PlayQueue {
                group_id: Some("grp-1".into()),
                playlist_item_id: Some("pl-42".into()),
                position_ms: Some(15_000.0),
            },
        );
        assert!(ok);
        assert_eq!(pq, Some((Some("pl-42".into()), Some(15_000.0))));
        assert_eq!(slot.as_ref().unwrap().group.playlist_item_id.as_deref(), Some("pl-42"));
    }

    #[test]
    fn remote_apply_guard_tracks_reentrancy_only() {
        let mut guard = RemoteApplyGuard::default();
        assert!(!guard.is_applying_remote());
        guard.enter();
        assert!(guard.is_applying_remote());
        guard.enter();
        guard.leave();
        assert!(guard.is_applying_remote());
        guard.leave();
        assert!(!guard.is_applying_remote());
    }

    #[test]
    fn parse_sync_groups_json_extracts_jellyfin_fields() {
        let json = serde_json::json!([
            {
                "GroupId": "grp-1",
                "GroupName": "Living Room",
                "Participants": ["Alice", "Bob"],
                "State": "Playing"
            },
            {
                "groupId": "grp-2",
                "groupName": "",
                "participants": [{"Username": "Carol"}],
                "state": "Paused"
            },
            {
                "GroupName": "Missing Id"
            }
        ]);
        let groups = parse_sync_groups_json(&json);
        assert_eq!(groups.len(), 2);
        assert_eq!(
            groups[0],
            SyncGroup {
                id: "grp-1".into(),
                name: "Living Room".into(),
                participants: vec!["Alice".into(), "Bob".into()],
                state: "Playing".into(),
                playlist_item_id: None,
            }
        );
        assert_eq!(
            groups[1],
            SyncGroup {
                id: "grp-2".into(),
                name: "Watch Together".into(),
                participants: vec!["Carol".into()],
                state: "Paused".into(),
                playlist_item_id: None,
            }
        );
    }
}
