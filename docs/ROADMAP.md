# `remux-client` Personal Fork: Peer Benchmark & All-Platform Roadmap

> [!NOTE]
> **Scope & Evidence Basis (2026-12-15)**
> This benchmark and roadmap targets a **personal fork** (`legendary-cookie/remux-client`) covering **all platforms** (Android phone, Android TV, iOS/iPadOS, Windows, macOS, Linux/Steam Deck, Web).
> - **Local code verified directly:** `remux-client` (`HEAD ad978a7`) and `remux-wave1` (`HEAD 378a5ee3`).
> - **Peer repos audited via GitHub API snapshots + targeted source checks:** 13 Jellyfin-family repos (`Moonfin-Core`, `Moonfin-Client/Plugin`, `streamyfin`, `jellyfin-plugin-streamyfin`, `Wholphin`, `jellyfin-plugin-wholphin`, `findroid`, `Fladder`, `Swiftfin`, `jellyfin-androidtv`, `jellyfin-desktop`, `Void-for-jellyfin`, `VoidTV-for-jellyfin`) and 6 Stremio-family repos (`stremio-web`, `stremio-core`, `NuvioMobile`, `NuvioTV` incl. `STREAM_FALLBACK.md`, `NuvioDesktop`, `AIOStreams`), plus deep-file checks (`Swiftfin/Documentation/players.md`, `streamyfin/.claude/learned-facts/`, `Wholphin` file tree).
> - **Unverified / background-only items** (closed-source `Infuse`, `Omni`, `Fusion`, `Vidi`) are explicitly tagged *[unverified/background]*.

---

## 1. Core Architectural Thesis

`remux-client` sits in a uniquely strong position compared to both ecosystems:

1. **Unlike standalone Stremio clients** (`Stremio`, `Nuvio`, `Omni`, `Fusion`, `Vidi`), `remux-client` has a real Rust backend (`remux`) that aggregates addons once, probes streams, caches/proxies debrid & usenet securely (no debrid tokens on phones), transcodes when needed, and speaks Jellyfin's API natively. Even `AIOStreams` is now converging on Remux's exact architecture ("every configuration is also a media server... any Jellyfin app signs in to it").
2. **Unlike third-party Jellyfin clients** (`Streamyfin`, `Moonfin`, `Wholphin`), we own **both** the client fork and the Remux server — eliminating fragile multi-server companion plugins (C# Jellyfin plugin vs Emby vs Go) and letting us ship typed stream provenance, chapters, trickplay, settings policies, and watch-party rooms as first-class APIs.
3. **Unlike Flutter/React Native wrappers** (`Moonfin`, `Fladder`, `Streamyfin`), `remux-client`'s Rust + Native Shell (NSH) architecture keeps the UI fast on weak TVs/phones while keeping platform bridges thin — **provided** we introduce a clean Rust `PlayerEngine` abstraction rather than duplicating playback logic per platform.

```mermaid
flowchart TB
    subgraph Server["remux-server (Rust — Single Source of Truth)"]
        S1["Jellyfin API + Remux Extensions"]
        S2["Stremio Addons / Debrid / Usenet / Probe"]
        S3["Typed provider_info + Stream Ranking + Blocklist"]
        S4["Chapters, Segments, Trickplay, Multi-Ratings"]
        S5["Server-Composed Home Rows, PINs, Sync Rooms"]
    end

    subgraph Core["remux-client Shared Rust Core (NSH 0.9+)"]
        C1["HTTP Client (Custom Headers + mTLS + WS Events)"]
        C2["DeviceCapabilityProfile + EngineSelector"]
        C3["PlayerEngine Trait + In-Place Track Map (MediaStream.Index)"]
        C4["Structured Stream Picker + Filter Chips"]
        C5["Auto-Play + FailoverPolicy + BingeMatcher"]
        C6["Persisted Download Queue + FocusPersistManager"]
    end

    subgraph Shells["Thin Platform Shells"]
        P1["Android Phone & TV (Media3 + opt-in libmpv + RefreshRate + WatchNext)"]
        P2["iOS / iPadOS (MPVKit + AVPlayer DV/AirPlay)"]
        P3["Windows / macOS / Linux / Steam Deck (libmpv + MPRIS/SMTC + mpv.conf)"]
        P4["Web (HTML5 Video + Shaka HLS + Audio MediaSession)"]
    end

    Server <--> C1
    C1 --> C2 & C4 & C5 & C6
    C2 --> C3
    C3 & C6 --> P1 & P2 & P3 & P4
```

---

## 2. Baseline Code Audit (`remux-client` & `remux-wave1`)

### 2.1 Current All-Platform Parity Matrix (`remux-client` `ad978a7`)

| Capability | Android Phone | Android TV | iOS | Windows | macOS | Linux / Steam Deck | Web |
|---|---|---|---|---|---|---|---|
| **Video Player** | Yes (ExoPlayer / Media3 1.11.1) | Yes (ExoPlayer) | **Missing** (no `nsh-platform-ios`) | **Missing** (`player.rs:1017` falls through to `remux.exo`) | Yes (`mpv` `gpu-next` / VideoToolbox) | Yes (`libmpv.so.2` + EGL / VA-API) | Yes (`<video>` + Shaka) |
| **In-Place Audio Switch** | Partial (whitelisted codecs only; else forces server transcode) | Partial | — | — | Yes (mpv in-player) | Yes (mpv in-player) | **No** (restarts stream) |
| **Text / ASS Subtitles** | Partial (`ExoView.java:177-182` flattens cues → **ASS styling lost**) | Partial | — | — | Yes (mpv/libass) | Yes (mpv/libass) | WebVTT only |
| **PGS / VobSub Subs** | PGS/DVB via `PictureCues`; VobSub burned in (transcode) | Same | — | — | Yes (mpv) | Yes (mpv) | Burned in (transcode) |
| **Sub Sync & Style** | Yes (`player.rs:1220`) | Yes | — | — | Yes (`subtitle_style.rs`) | Yes | Yes (cue re-parse) |
| **HDR / Dolby Vision** | HDR10; DV P7/8 → HDR10 fallback; P5 if DV decoder | Same + tunneled DV | — | — | Yes (EDR hint) | Auto tone-map | Basic `supports_hdr` |
| **Music Player** | Yes (`MusicService` + MediaSession) | Yes (bar unreachable by remote) | **No** | **No** | **No** | **No** | **No** |
| **Offline Downloads** | Yes (`DownloadManager`, original file only) | Excluded | **No** | **No** | **No** | **No** | Browser Save-As |
| **Casting** | Cast v2 (`src/cast/*`, untested) | Hidden | — | Unusable | Untested | Untested | No |
| **TV / Gamepad Focus** | D-pad partial | Yes (`tv_focus.rs`) | No | No | Keyboard | Steam Deck (`28de:11ff`), gamescope | Keyboard |
| **PiP / Gestures / Deep Links** | **None** | **None** | **None** | **None** | **None** | **None** | Hash routes (`address.rs`) |

### 2.2 Highest-Impact Client Bottlenecks Found in Code

1. **Audio switch forces server transcode** ([src/player/stream.rs](file:///C:/Users/Zhen%20Li/Documents/ChatGPT/home%20server/remux-client/src/player/stream.rs#L117-L121)): Sets `enable_direct_play = Some(false)` whenever `audio.is_some()`. Switching to a non-default DTS/TrueHD/unwhitelisted track restarts the session as a server transcode even when a local player (`mpv` / Media3) can switch tracks in-place.
2. **`MediaSource` discards most server metadata** ([src/media.rs](file:///C:/Users/Zhen%20Li/Documents/ChatGPT/home%20server/remux-client/src/media.rs#L150-L210)): Only keeps `id`, `name`, and 6 `MediaStream` fields (`index`, `title`, `display_title`, `type_`, `bit_rate`, `dv_profile`). Already-deserialized fields dropped before the UI: `size`, `bitrate`, `container`, `supports_direct_play`, `transcoding_reasons`, `video_range_type`, `width/height`, `bit_depth`, `channels/channel_layout`, `audio_spatial_format`, `hdr10_plus_present_flag`, `is_default/forced/hearing_impaired/original`, `media_attachments` (ASS fonts), `required_http_headers`, `remux.source` (`ProbeOrigin`), and `remux.provider_info`.
3. **Flat, mandatory version picker** ([src/components/play_choice.rs](file:///C:/Users/Zhen%20Li/Documents/ChatGPT/home%20server/remux-client/src/components/play_choice.rs#L31-L56)): Always opens the sheet on Play (even with 1 version), renders plain text (`source.title()` / `source.subtitle()`), has no badges, no filter chips, no auto-play mode, and no automatic failover to the next version on failure.
4. **Monolithic player & scattered `cfg!` gating**: [src/pages/player.rs](file:///C:/Users/Zhen%20Li/Documents/ChatGPT/home%20server/remux-client/src/pages/player.rs) (1,498 lines) mixes UI, TV focus, retry policy, and reporting; platform gates are scattered across `capabilities.rs`, `player.rs`, `music/mod.rs`, and `downloads/mod.rs`.
5. **Hard-coded networking limits** ([src/capabilities.rs](file:///C:/Users/Zhen%20Li/Documents/ChatGPT/home%20server/remux-client/src/capabilities.rs#L378-L379), [src/settings.rs](file:///C:/Users/Zhen%20Li/Documents/ChatGPT/home%20server/remux-client/src/settings.rs)): Hard-coded `120_000_000` bps max streaming bitrate; no custom HTTP headers (Cloudflare Access / Pangolin), no mTLS, no manual max-bitrate cap.

### 2.3 `remux` Server APIs: Already Built vs Missing

| Status | Endpoints / DTOs (`remux-wave1`) | Opportunity for `remux-client` |
|---|---|---|
| **Already built, unused by client** | `GET /remux/streams/{id}`, `GET /remux/meta/{kind}/{id}`, `GET /remux/watch-providers` | Streaming-service hubs (Netflix/Disney+/etc.) & rich stream metadata |
| **Already built, unused by client** | `POST/DELETE /remux/users/{id}/ignored/{id}`, `/UserItems/{id}/Rating`, `BaseItemDto.remux.{stremio_id,promoted,digital_release_date,ignored}` | Hide/ignore items, user star ratings, digital-release badges |
| **Already built, unused by client** | `/Items/{id}/Similar`, `/Items/Suggestions`, `/Movies/Recommendations`, `/Shows/Recommendations`, `/Shows/Upcoming` | Rich detail page ("More like this") & upcoming calendar |
| **Already built, unused by client** | `GET /Audio/{id}/Lyrics` (`lrclib` addon), `/*/InstantMix`, `/Items/{id}/SpecialFeatures`, `/ThemeSongs` | Music lyrics view, radio/instant mix, extras, optional detail theme songs |
| **Already built, unused by client** | `GET /Videos/{id}/{src}/Attachments/{index}`, `/Subtitles/{idx}/Stream.{vtt,srt,ass}` | Embedded ASS font delivery & native ASS stream fetch instead of VTT-only |
| **Already built, unused by client** | `/websocket` (`Sessions`, `Play`, `UserDataChanged`, `LibraryChanged`), `/Remux/Users/{id}/Trackers*` | Live home/Continue Watching updates without pull-to-refresh; Trakt/tracker status |
| **Missing / stubbed on server** | **Chapters** (`BaseItemDto.chapters` commented out at `sdks/remux/mod.rs:5317`, though RemuxDB/probe extract chapters) | Uncomment/serialize `ChapterInfo` DTO so client can render seek-bar ticks & chapter jumps |
| **Missing / stubbed on server** | **Trickplay** (enum exists, no sprite generation or `/Videos/{id}/Trickplay/...` routes) | Generate trickplay sprites at ingest/background for timeline scrub previews |
| **Missing / stubbed on server** | **Remote Subtitle Download** (`POST /Items/{id}/RemoteSearch/Subtitles/{id}` is a 204 no-op at `remote_search.rs:331-342`) | Persist chosen subtitle + wire OpenSubtitles/hash match alongside Stremio subtitle addons |
| **Missing / stubbed on server** | **Typed `provider_info` & Multi-Source Ratings** (`provider_info` is untyped `Value`; `BaseItemDto` only has critic + community ratings) | Type `{kind, cached, addon, release_group, seeders}` + add `ratings: [{source, value, votes}]` (IMDb/RT/MC/Letterboxd) |
| **Missing / stubbed on server** | **SyncPlay / Watch Party** (`GET /syncplay/list` returns `[]` at `system.rs:403-409`) | Build one clean native WebSocket sync-room protocol (avoid dual protocols) |
| **Missing / stubbed on server** | **Playable Trailer URL & Transcode-for-Download** (`yt-dlp` addon exists, no client trailer route; only raw `GET /Items/{id}/file`) | Expose resolved trailer stream URL + quality-capped download transcode endpoint |

> [!IMPORTANT]
> **SDK Drift Note:** `remux-client/Cargo.toml` currently pins `remux-sdks` to `lostb1t/remux@main`. Before consuming any `remux-wave1` DTO additions, diff or repoint `remux-sdks` to your personal `remux` fork/branch.

---

## 3. Peer Benchmark Matrix: Jellyfin Clients (9 Families, 13 Repos)

Legend: **Yes** = verified in repo README/tree/docs; **n/s** = not stated in snapshot (not necessarily absent).

| Capability | Moonfin (`Moonfin-Core`) | Streamyfin (`streamyfin`) | Wholphin (`Wholphin`) | Findroid (`findroid`) | Fladder (`Fladder`) | Swiftfin (`Swiftfin`) | Void / VoidTV (`Void*`) | `jellyfin-androidtv` | `jellyfin-desktop` |
|---|---|---|---|---|---|---|---|---|---|
| **Player Engine(s)** | `mpv` + native per platform | `mpv` (MPVKit); ExoPlayer opt-in ATV | ExoPlayer (+ext audio/ASS/AV1 sw) or `mpv` | ExoPlayer or `mpv` | Native Android + platform players | `mpv` default + AVPlayer (`players.md`) | `mpv` + Media3 switchable | Media3 + external player | `libmpv` (`mpvqt`) |
| **DV / HDR Handling** | DV P7 direct on Apple/ATV; real-time convert elsewhere | n/s | n/s | Direct play only | Direct + transcode | HDR/DV force-transcode toggles | **DV P7 MEL & FEL direct (drops FEL → base+RPU, "Shield-style"); DV off toggle** | n/s | `mpv` tone-map |
| **Audio Passthrough** | Yes | n/s | Yes (Media3) | Yes | n/s | AVPlayer / mpv | Yes (Media3) | Yes | Yes (`mpv`) |
| **Trickplay / Chapters** | Trickplay (thumb/filmstrip/full) | Trickplay previews | Trickplay + chapters + queue in-player | Trickplay + chapter markers & gestures | Trickplay (`TrickplayOverlay.kt`) | Chapters & Trickplay | n/s | Chapters | Chapters |
| **Skip Segments** | Intro/credits + SponsorBlock | Skip button | `SkipSegmentButton.kt` | **Skip button + Auto-Skip** | Media-segment skip | `MediaSegmentType` | Skip intro (`SegmentDto`) | Skip button | Skip button |
| **TV Remote & Refresh Rate** | D-pad, screensaver, quick channel | Top Shelf / ATV launcher rows | **Auto refresh-rate + res switching**, D-pad seek, screensaver | Planned | D-pad planned | `FocusCoordinator.swift`, tvOS framerate match (AVPlayer) | TV layout + pre-play HDR/codec info | `FocusPersistManager.kt` | Apple Remote map, MPRIS |
| **Mobile / Desktop UX** | Desktop mini-player, 9 detail styles | Custom UI, Seerr | Android TV only | **PiP, `PlayerGestureHelper`**, speed | Keyboard shortcuts, adaptive layout | PiP (iOS), Aspect Fill, Secondary Sub (mpv) | PiP | TV only | Per-profile `mpv.conf`, MPRIS |
| **Subtitles & ASS** | Remote download + **bundled Noto fonts** | ASS via mpv | **In-player search/download**, mpv ASS, delay | ASS via mpv | `SubtitlePicker.kt` | mpv ASS + secondary sub + offset | ASS via mpv, offset, size | Basic | Full `libass` |
| **Offline Downloads** | Original + transcoded, **auto-download next episodes**, smart cleanup | Original + server transcode-on-download | n/s | Direct-play downloads | Sync items + progress | n/s | Quality presets, Wi-Fi only, auto-cleanup | n/a | n/a |
| **Auth / Security** | **mTLS** (phone-to-TV cert send), PIN profiles, Kids Mode | **Custom HTTP auth headers** (CF Access / Pangolin) | PIN profile switch, per-user lang | Multi-server | Multi-profile/server | Multi-account | mTLS, QR login | Multi-user | Per-profile dirs |
| **Sync / Watch Party** | Watch Parties + SyncPlay | SyncPlay | n/s | Planned | n/s | `SyncPlayUserAccessType` | WebSocket present | n/s | n/s |

### Battle-Tested Production Pitfalls Extracted from Peer Repos

- **`streamyfin/.claude/learned-facts/` goldmine:**
  - `android-tv-modal-close-loses-focus.md` — modals/sheets closing without restoring focus break D-pad navigation; fix structurally via a `FocusPersistManager` (like `jellyfin-androidtv` / `Swiftfin`).
  - `amlogic-fra-fires-before-real-framerate.md` & `amlogic-dts-decoder-silent.md` — Amlogic TV boxes (onn 4K, Mi TV, Shield-adjacent SoCs) emit premature framerate events and silent DTS tracks; guard refresh-rate switching with a settled-frame delay and allow per-device DTS decode fallback.
  - `exoplayer-loadcontrol-time-not-bytes.md` — configure ExoPlayer buffering by duration, not byte count (byte caps starve high-bitrate 4K remuxes).
  - `mpv-avfoundation-composite-osd-ordering.md` & `avaudiosession-calls-block-on-the-audio-server.md` — critical for our iOS/macOS `mpv` bridge: keep `AVAudioSession` off the main thread and enforce OSD compositing order.
  - 9 separate `cast-*.md` bug notes — Chromecast session state machines are notoriously brittle; stabilize core playback first and keep Cast cleanly isolated.
- **`Swiftfin/Documentation/players.md` Apple Trade-Offs:**
  - `mpv` on iOS/macOS unlocks MKV, MPEG-TS, DTS/TrueHD, Opus, ASS/PGS, secondary subtitles, and audio/sub offset, **but** cannot hand off to AirPlay Video or tvOS native framerate matching (`AVPlayer` does both). Having `mpv` as default + optional `AVPlayer` fallback gives Apple users the best of both worlds (Infuse-class UX *[background]*).

---

## 4. Peer Benchmark Matrix: Stremio & Stremio-Ecosystem Clients

Legend: **Yes** = verified in README/paths/docs; **Partial** = inferred from verified file names; **Bg** = background knowledge (closed-source Apple apps).

| Capability | Stremio (`stremio-web` / `stremio-core`) | Nuvio (`Mobile` / `TV` / `Desktop`) | AIOStreams (+ Apps) | Omni / Fusion / Vidi *[Bg]* |
|---|---|---|---|---|
| **Stream Picker Cards & Badges** | Core `Stream` model (`stremio-core` MIT Rust) | `UsenetSourcesCardTest`, `LightweightCard*` | **Gold standard:** structured badges (res, encode, DV/HDR, audio, size, bitrate, cached, seeders, language), live custom formatter | Compact scannable cards with res/HDR/size badges |
| **Quick Filters & Sorting** | Synced sorting presets (`stream_sorting.rs`) | MDBList reorder | **Saved quick filters** + scored sorting per Movie / Series / Anime / Cached | Fusion: highly customizable; Omni: relies on addon order |
| **Auto-Play & Failover** | External player tracking | **Verified `STREAM_FALLBACK.md`:** up to 5 attempts, displayed order, never wraps, dedupes by playback identity, keeps position/paused state, instant cancel on Back, fresh queue per episode | Backup addon groups + release blocklist | **Omni:** true background Auto-Play of top stream + auto-next |
| **Binge Stream Continuity** | `streams_bucket.rs` remembers stream per title | — | Auto-next episode | Remember last quality/group across episodes |
| **Household Profiles & PINs** | `profiles_manager.rs` | **PIN-protected per-profile DataStores** (`ProtectedProfilePreferencesTest`) | Household users w/ optional PIN + Quick Connect on TV | Per-device / iCloud sync (Vidi) |
| **Catalogs & Discover UX** | Addon catalogs, spotlight, calendar, Trakt, `continue_watching_preview`, `stremio-watched-bitfield` | **Rating icons (`assets/ratings/icons`)**, MDBList, YouTube trailers, collections | Rename/merge/hide catalogs, RPDB posters, calendar, trailers, "Watch Next" TV launcher row | Clean tvOS hubs & catalogs |
| **Engines & External Handoff** | `external_player_link.rs` | ExoPlayer (Media3) + MPVKit + **DV7/`libdovi`** + **ASR `audiosync/`** | WebGPU (web), `mpv` (desktop/Android), ExoPlayer, **libass everywhere**, `ExternalPlayers.kt` (VLC/Infuse) | AVPlayer / KSPlayer / Infuse handoff |
| **License** | `stremio-core`: **MIT** (Rust!); `stremio-web`: **GPL-2.0** | **GPL-3.0** | MIT/OSS (verify per package) | Closed-source |

> [!WARNING]
> **License Hygiene:** `stremio-core` is **MIT** (and Rust), so architectural patterns/crates can be referenced cleanly. `stremio-web` (GPL-2.0), `Nuvio*` (GPL-3.0), `Wholphin` (GPL-2.0), and `Void*` (GPL-3.0) are copyleft — study their UX and documented specs (like `STREAM_FALLBACK.md`), **never copy source code** into an MIT/Apache codebase.

---

## 5. Anti-Patterns & Scope Traps (Explicitly Reject)

| Trap | Seen in | Why we reject it for `remux-client` |
|---|---|---|
| **Kitchen-sink multi-server & non-video bloat** | Moonfin (Plex/Emby/Silo, retro gaming libretro cores, ebooks, comics, Theme Store, 9 detail layouts) | Destroys maintainability for a personal fork and bloats TV/mobile performance. Keep Remux + Jellyfin only and 1 cohesive dark glass design ([DESIGN.md](file:///C:/Users/Zhen%20Li/Documents/ChatGPT/home%20server/remux-client/DESIGN.md)). |
| **Per-server companion plugins** | Moonbase (C# × 2 + Go), Streamyfin (`jf11`/`jf12`) | We own `remux` server — build settings sync, home rows, PINs, ratings, and watch parties directly into `remux` APIs. |
| **Client-side DV P7 real-time conversion** | Moonfin (non-ATV), Nuvio (`libdovi`) | Heavy and device-fragile on weak hardware. Do P7→P8/HDR10 alternate remuxing on `remux` server (and drop FEL to base+RPU in Media3/mpv like Void/Shield where supported). |
| **Direct-play-only dogma** | Findroid | Breaks on unsupported codecs or slow mobile links. Keep server transcode as the final step of the fallback chain. |
| **Dual sync protocols & multi-cast sprawl** | Moonfin (SyncPlay + Watch Parties; Cast + AirPlay + DLNA) | Pick **one** native WebSocket watch-party protocol; keep Cast isolated and add AirPlay only natively on Apple AVPlayer. |
| **Client-only watchlists / local-only PINs** | Void (local watchlist), Nuvio (client-side PIN prefs) | Causes cross-device drift and bypassable locks. Server user state is always authoritative. |
| **External relay dependencies** | Streamyfin Expo push relay, Moonfin hosted push | Avoid third-party cloud relays in a self-hosted personal fork. |

---

## 6. Phased All-Platform Implementation Roadmap (Waves 0–5)

### Wave 0 — Fork Foundation & Playback Core Refactor (Prerequisite)
- **Fork branch setup:** Create a clean integration branch (`fork/main`) off `origin/main` in `legendary-cookie/remux-client`, cherry-picking your verified fix branches (`fix/downloads-concurrency-and-fallback-row`, `fix/offline-progress-sync-and-stop-flush`, `fix/series-episode-prefer-regular-seasons`), without touching active upstream PR branches.
- **Decompose `src/pages/player.rs` (1,498 lines)** into clean Rust core modules:
  - `PlayerEngine` trait (`load`, `play/pause/seek`, `set_audio`, `set_sub`, `set_speed`, `set_aspect`, event stream with `position`, `buffered_ms`, `tracks`, `stats`, `error{recoverable}`).
  - Pure, unit-testable `EngineSelector` (`DeviceCapabilityProfile` + `MediaSource` + user prefs → `(EngineKind, PlayMethod)`), covered by fixture tests for DV P5/P7/P8, HDR10+, TrueHD/DTS, ASS/PGS/VobSub.
  - **Canonical track IDs:** Use server `MediaStream.Index` everywhere above engine adapters (eliminates off-by-one `aid`/`sid` bugs).
  - Centralize scattered `cfg!` platform capability checks into one `PlatformCapabilities` module.

### Wave 1 — High-Impact Client-Only Wins (Zero Server Changes Required)
Every item here uses data `remux` / Jellyfin **already sends** today:
1. **Widen `MediaSource` & `MediaStream` models** ([src/media.rs](file:///C:/Users/Zhen%20Li/Documents/ChatGPT/home%20server/remux-client/src/media.rs)): Retain `size`, `bitrate`, `container`, `supports_direct_play`, `transcoding_reasons`, `video_range_type`, `width/height`, `bit_depth`, `channels`, `channel_layout`, `audio_spatial_format`, `hdr10_plus_present_flag`, `is_default/forced/hearing_impaired/original`, `media_attachments`, `required_http_headers`, and `ProbeOrigin`.
2. **Next-Gen Structured Stream Picker** ([src/components/play_choice.rs](file:///C:/Users/Zhen%20Li/Documents/ChatGPT/home%20server/remux-client/src/components/play_choice.rs)): Replace flat text rows with scannable badge cards (`4K`, `DV P8`/`HDR10+`, `Atmos 7.1`, `18.4 GB · 24 Mbps`, `Direct Play`/`Transcode`, muted `Unverified` for `FilenameGuess`) + dynamic filter chips (shown only when >1 distinct value exists) while preserving existing TV focus logic.
3. **Zero-Friction Playback Loop**:
   - Setting: `Version choice: Auto-play best | Always ask` (long-press Play or TV "Versions" button opens picker manually).
   - **Nuvio-hardened `FailoverPolicy`**: Shared attempt budget (default 3–5), strict displayed/filtered order (never wraps), deduplicate by playback identity, preserve playback position & paused state on mid-stream failure, propagate cancellation immediately on Back/new selection/background, distinguish explicit load/end-file errors from natural EOF, fresh queue per episode.
4. **In-Place Direct Play Audio & Subtitle Switching** ([src/player/stream.rs](file:///C:/Users/Zhen%20Li/Documents/ChatGPT/home%20server/remux-client/src/player/stream.rs)): Switch embedded audio/sub tracks inside ExoPlayer and `mpv` without setting `enable_direct_play = Some(false)`; only re-request `PlaybackInfo` for server transcode or picture-sub burn-in. Add Void-style "remember audio/sub language across episodes" and "prefer same release/folder on next episode".
5. **Player HUD & Quality Controls**:
   - **Buffered range** on `seek_bar` (Exo/mpv/web).
   - **Stats for Nerds** toggleable overlay (engine, Direct Play/Remux/Transcode + reason, video/audio codec, HDR/DV path, bitrate, buffer health, dropped frames).
   - **Auto-Skip segments** toggle (per kind: Intro / Recap / Outro / Commercial).
   - **Manual Max-Bitrate cap** setting (replaces hard-coded 120 Mbps) + **Custom HTTP Auth Headers** (Cloudflare Access / Pangolin) & **mTLS** support in shared HTTP client.

### Wave 2 — True All-Platform Player & Media Parity
1. **Windows Native `mpv` Player** (`src/player/mpv_win.rs`): Port `mpv_linux.rs`'s `libloading` (`libmpv-2.dll`) approach to Windows with native OpenGL/D3D render surface and hardware decode (`d3d11va` / `dxva2`).
2. **iOS / iPadOS Native Build & Dual Player** (`nsh-platform-ios` + Swift bridge reusing `macos/RemuxMpv` shape): `MPVKit` default (MKV/ASS/PGS/DTS/TrueHD/offset) + opt-in `AVPlayer` mode (AirPlay Video, native DV/HDR efficiency), keeping `AVAudioSession` off-main-thread and strict OSD layering per Streamyfin's learned-facts.
3. **Android Opt-In `libmpv` Backend + Fallback Subtitle Fonts**: Add optional `mpv` engine toggle on Android phone/TV alongside Media3/ExoPlayer — unlocks native `libass` ASS/SSA styling, VobSub direct play, and DV Profile 7 MEL/FEL base+RPU playback (VoidTV pattern). Bundle Noto fallback subtitle fonts (Moonfin pattern) for CJK/Arabic/multi-script rendering, and configure Media3 `LoadControl` by time rather than bytes.
4. **Music Player Everywhere + Lyrics & Instant Mix**:
   - Web `<audio>` + Media Session API; Desktop audio backend + MPRIS (Linux) / SMTC (Windows) / Now Playing (macOS); iOS `AVPlayer` background audio.
   - Wire already-existing server endpoints: `GET /Audio/{id}/Lyrics` (lrclib) and `InstantMix`, plus make the music bar reachable by TV remote.

### Wave 3 — Couch (TV) & Mobile/Desktop Ergonomics
1. **TV Excellence (Android TV + Steam Deck / Linux HTPC)**:
   - Formal **`FocusPersistManager`** across pages, modals, and sheets (eliminates focus-loss bugs).
   - **Hardware remote media keys** (`PLAY_PAUSE`, `REWIND`, `FAST_FORWARD`, `STOP`, channel up/down).
   - **Android TV Auto Refresh-Rate & Resolution Switching** (`Display.Mode`), guarded against Amlogic early-FRA bugs with a settled-frame delay.
   - **Android TV "Watch Next" launcher channel** (Continue Watching / Next Up on OS home screen).
   - **Screensaver / Ambient Poster Wall** + **Living-Room Profile Picker** on TV launch (built on `account.rs` / `session.rs`).
   - Verify Steam Deck / non-Steam gamepads across player controls and music bar.
2. **Mobile & Desktop Polish**:
   - **Mobile gestures** (`PlayerGestureHelper` style): left-edge brightness, right-edge volume, double-tap ±10s, press-and-hold 2x speed, **Aspect Ratio / Zoom** toggle (Fit / Fill / Crop), and **Picture-in-Picture (PiP)**.
   - **Desktop power features**: Allow-listed user `mpv.conf` per profile, desktop mini-player bar, full keyboard shortcut map, Apple Remote / media-key bindings.
   - **External Player Escape Hatch**: "Open in VLC / Infuse / Just Player / mpv" on version sheet and playback failure screen (modeled on `stremio-core`'s `external_player_link.rs`).
   - **OS Deep Links**: Register `remux://` URL scheme and Android/iOS app links routing into existing `address.rs`.

### Wave 4 — Joint `remux` Server + Client Ecosystem Upgrades
1. **Wire Unused Existing Server APIs First (client-only against current `remux`):**
   - Detail page: **Similar / Recommendations / Special Features / Optional Theme Songs**.
   - Discover & Home: **Streaming Service Hubs** (`/remux/watch-providers`), **Upcoming episodes calendar** (`/Shows/Upcoming`), **Ignore/Hide** action, **User star ratings**.
   - Live sync: Subscribe to `/websocket` (`UserDataChanged`, `LibraryChanged`, `Sessions`) so Continue Watching & library views update live across devices.
   - Fetch ASS font attachments (`/Videos/{id}/{src}/Attachments/{index}`) and raw `.ass` subtitle streams for `mpv`.
2. **Targeted `remux` Server Additions (unlocking full parity with top peers):**
   - **Typed `MediaSourceRemuxInfo.provider_info`**: `{ kind: Local|Debrid|Usenet|Direct, cached: bool, addon: String, release_group: Option<String>, seeders: Option<u32> }` → unlocks cached ⚡ / addon / source badges + **Binge Stream Continuity** + **Failed-Source Blocklist Feedback**.
   - **Chapters DTO**: Uncomment and serialize `BaseItemDto.chapters` from RemuxDB/probe → instant chapter markers & chapter-skip gestures.
   - **Trickplay Pipeline**: Sprite generation + `/Videos/{id}/Trickplay/...` routes → timeline scrub thumbnails across all clients.
   - **Working Remote Subtitle Search & Persist**: Replace 204 stub in `remote_search.rs` with real save + OpenSubtitles/Stremio addon search from in-player sheet.
   - **Multi-Source Ratings** (`ratings: [{source, value, votes}]` for IMDb/RT/Metacritic/Letterboxd) + **Playable Trailer URL** (via existing `yt-dlp` addon).
   - **Server-Composed Home Rows, Settings Policy & Profiles**: Paged home-row specs, Free/Suggested/Locked synced settings (Streamyfin/Moonbase model), server-side Continue Watching series dedupe, server-verified profile PINs, and optional server-side DV P7→P8 alternate remux.

### Wave 5 — Offline Downloads 2.0 & Watch Together
1. **Cross-Platform Persisted Rust Download Queue**: Extend downloads from Android-phone-only to **iOS, Windows, macOS, and Linux** using one Rust state machine + thin OS background executors (WorkManager / BGTask / desktop worker).
2. **Smart & Transcoded Downloads**: Server transcode-on-download presets (e.g., 1080p/720p H.264/HEVC for travel), "Keep next N unwatched episodes", auto-delete after watched, pause/resume, storage quota indicator, bundled offline subtitles & trickplay.
3. **Native Watch Party (Single Protocol)**: One lightweight WebSocket room protocol in `remux` server + minimal lobby/sync HUD in `remux-client` (play/pause/seek sync + reaction/status toast, without maintaining legacy Jellyfin SyncPlay separately).

---

## 7. Recommended Verification Gates (Per Wave)

- **Automated unit & fixture tests:** `EngineSelector` codec/HDR/DV matrix fixtures; `source_badges()` unit tests against real `MediaSourceInfo` JSON (including `FilenameGuess`, DV P5/P7/P8, TrueHD/Atmos); `FailoverPolicy` state-machine tests (budget, cancel, EOF vs error, episode boundary); `BingeMatcher` scoring tests.
- **Formatting & strict lint:** `cargo fmt --all -- --check` and `RUSTFLAGS="-D warnings" cargo test` across every touched target.
- **Live E2E & device matrix:** Existing Maestro TV/phone flows (`e2e/tv`, `e2e/phone`) + Playwright/NSH web tests (`tests/web.test.tsx`) against a live local `remux-server` instance, plus real-device smoke tests (Android TV box for refresh-rate/focus/DV, Android phone for gestures/PiP/downloads, Windows/Linux/macOS for `mpv`, iOS for MPVKit/AVPlayer).
- **Cross-family risk-gate review:** Independent review by a different model family before merging major architectural waves (especially `PlayerEngine`, `FailoverPolicy`, and server DTO changes).
