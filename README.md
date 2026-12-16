<div align="center">
   <img width="200" height="200" src="logo-remux-plus.png" alt="Remux Plus Logo">
</div>

<div align="center">
  <h1><b>Remux Plus Client</b></h1>
  <p><i>An enhanced multi-platform client for Remux Plus and Jellyfin servers, written in Rust</i></p>
</div>

---

**Remux Plus Client** is a personal fork of [lostb1t/remux-client](https://github.com/lostb1t/remux-client) built for [Remux Plus](https://github.com/legendary-cookie/remux-plus) and Jellyfin servers. One Rust + [Native Shell](https://nsh.dev) codebase targeting Web (WASM), Windows, macOS, Linux/Steam Deck, and Android Phone/TV.

## What's New in Remux Plus Client

- **Live Themes, Fonts & Moonfin-Style Customization**
  7 cinema-grade themes (`Cinema Emerald`, `Obsidian OLED`, `Warm Studio`, `Arctic Slate`, `Nord Frost`, `Daylight`, `Classic Monochrome`), 7 accent overrides, 5 UI font families, 4 font sizes (`90%`–`125%`), 4 corner styles, 3 card densities, and customizable Home/Discover sections — all applied live without restarting.
- **Watch History, Viewing Stats & Personalized Recommendations**
  Full History & Stats hub (total watch time, movies/episodes watched, viewing streaks, top genres, 14-day activity chart, most-watched shows, chronological watch history, and genre-affinity recommendations) plus Home screen *"Recommended for you"* and *"Recently watched"* rows.
- **Structured Stream Picker, Auto-Play & Automatic Failover**
  Structured stream badges (`4K`/`1080p`/`720p`, `DV`/`HDR10+`, codec, audio layout, bitrate, size, `Direct`/`Transcode`, `Cached`/`Debrid`/`Local`), dynamic filter chips, Auto-play best version, Binge Stream Continuity across episodes, and Nuvio-style automatic stream failover.
- **Enhanced Video Player Across Platforms**
  Native Windows `libmpv` Direct2D renderer (with allow-listed `mpv.conf` & raw `.ass` subtitles), in-place Direct Play audio/subtitle switching, per-series track memory, buffered seek bar, Stats for Nerds HUD (`i`), Aspect Modes (`Fit`/`Fill`/`Zoom`, `z`), Chapters + Trickplay scrub preview (`[`/`]`), one-shot Auto-Skip segments, configurable seek step, 3-zone double-tap seek, quick `2×` boost, Keyboard Shortcuts (`?`), in-player Remote Subtitle Search & Download, and external player handoff.
- **Native Watch Together (SyncPlay)**
  Create, join, and leave synced rooms with live WebSocket playback sync, drift projection (`±750 ms` deadband, `±5%` speed nudge, `>2.5 s` hard seek), and graceful fallback on servers without SyncPlay.
- **Desktop Downloads 2.0 & Cross-Platform Music**
  Constant-memory streaming desktop downloads with quality presets (`Original`/`1080p`/`720p`/`480p`), Smart Downloads (next N unwatched + auto-delete watched), cross-platform Music on Desktop & Web, synced Lyrics viewer, and Instant Mix.
- **TV & Living-Room Polish**
  Per-modal focus restoration, *"Who's watching?"* household profile picker, idle ambient backdrop screensaver, Android TV auto refresh-rate switching (with Amlogic FRA settle guard), hardware media keys, Linux gamepad controls, `remuxplus://` & `remux://` deep links, live WebSocket sync, and origin-bound custom HTTP headers.

## Remux Client vs Remux Plus Client

| Feature | Upstream `remux-client` | `remux-plus-client` |
| --- | --- | --- |
| **Themes & Typography** | Fixed single dark theme & system font | **7 live themes** (incl. Cinema Emerald, Obsidian OLED, Daylight Light), **7 accents**, **5 font families**, **4 font sizes** (`90%`–`125%`), **4 corner styles**, **3 card densities** |
| **Home & Discover Layout** | Fixed rows | **Customizable Home/Discover sections** (toggle Hero, Continue Watching, Recommendations, Watch History, Streaming Hubs) |
| **Watch History, Stats & Recommendations** | Not included | **Full History & Stats hub** (watch time, streaks, top genres, 14-day activity chart, most-watched shows, chronological history), **V2 SwiftRecs-inspired multi-row shelves** (*"Top Picks"*, *"Because you liked…"*, *"Hidden Gems"*), **9 Mood/Vibe chips**, `"Ready"` stream badge, and instant **"Not for me"** dismiss |
| **Stream Picker & Failover** | Plain-text source list; manual retry only | **Structured quality/audio/cache badges**, dynamic filter chips, **Auto-play best**, **Binge Stream Continuity**, **automatic stream failover** |
| **Audio & Subtitles** | Audio switch forces transcode; no online subtitle search | **In-place Direct Play switching**, per-series track memory, **raw `.ass` on desktop `mpv`**, **in-player Remote Subtitle Search & Download** |
| **Player HUD & Controls** | Basic seek bar | **Buffered seek bar**, **Stats for Nerds (`i`)**, **Aspect Modes (`z`)**, **Chapters & Trickplay preview**, **Auto-Skip**, configurable seek step, **double-tap seek**, **`2×` boost**, **Shortcuts (`?`)**, external player handoff |
| **Windows Desktop** | No working player | **Native `libmpv` Direct2D renderer** (`ID2D1Bitmap1`) + allow-listed `mpv.conf` + SHA-256 pinned `libmpv-2.dll` |
| **Music & Lyrics** | Android-only | **Android, Desktop (Windows/Linux `libmpv`), and Web (`<audio>` + Shaka)** + **synced Lyrics** + **Instant Mix** |
| **Downloads** | Android phone only | **Cross-platform Desktop Downloads 2.0**, quality presets (`Original`/`1080p`/`720p`/`480p`), **Smart Downloads** (next N + auto-delete watched) |
| **Watch Together** | Not included | **Native SyncPlay rooms** (create/join/leave, live WS sync, drift projection) |
| **TV & Live Sync** | Basic D-pad; polling only | **Modal focus stack**, **Profile picker**, **Ambient screensaver**, **Android TV FRA settle guard**, **Linux gamepad**, **`remuxplus://` deep links**, **live WebSocket sync**, **custom HTTP headers** |

---

## Screenshots

<p align="center">
  <img src="screenshots/phone-home.jpg" width="23%" alt="Home">
  <img src="screenshots/phone-live-tv.jpg" width="23%" alt="Live TV">
  <img src="screenshots/phone-detail.jpg" width="23%" alt="A film">
  <img src="screenshots/phone-music-player.jpg" width="23%" alt="Music player">
</p>

<p align="center">
  <img src="screenshots/tv-home.jpg" width="49%" alt="Home on Android TV">
  <img src="screenshots/tv-detail.jpg" width="49%" alt="A film on Android TV">
</p>

## Features

- **Made for the sofa**
  Home with a hero that you swipe or step through, *Next Up*, and one row per library. The whole
  app works with a touch screen, a mouse, a keyboard and a TV remote.

- **Films, shows and collections**
  Libraries, collections (box sets, also collections of collections), favorites, and a watchlist on
  a Remux server. Every title has a detail page with its ratings, its genres and the versions of it that
  the server has.

- **A player that plays everything**
  ExoPlayer on Android, native `libmpv` on Windows (Direct2D), Linux, and macOS, and Shaka/HTML5 on the web. In-place Direct Play audio & subtitle switching, per-series track memory, raw `.ass` subtitles on desktop `mpv`, structured stream picker badges & filters, automatic stream failover, Chapters + Trickplay scrub preview, Stats for Nerds (`i`), Aspect Modes (`z`), Auto-Skip segments, HDR/Dolby Vision, and Chromecast casting.

- **Live TV**
  A landing page with what is on now, the channels, and a guide.

- **Music & Lyrics everywhere**
  Albums, artists, playlists, Instant Mix, and synced Lyrics across Android, Desktop (Windows/Linux `libmpv`), and Web (`<audio>` + Shaka HLS).

- **Automatic quality** *(Remux server)*
  Measures the connection to the server (at the start, when the app comes back to the front, and
  when the network changes) and asks the server for versions that fit it. It is off by default.

- **More than one account**
  Sign in to several accounts and servers and switch between them without a password.

- **Android TV**
  Runs on a TV with the remote: every control can be reached with the D-pad.

- **Works with Remux Plus, Remux, and Jellyfin**
  Built for [Remux Plus](https://github.com/legendary-cookie/remux-plus) and [Remux](https://github.com/lostb1t/remux), and compatible with Jellyfin servers (with graceful fallback when Remux Plus-only endpoints are absent).

## Platform Support

| Platform | Video Engine | Status |
| --- | --- | --- |
| **Web (WASM)** | HTML5 `<video>` + Shaka HLS | Packaged (`nsh package --target web`) & live browser E2E verified |
| **Windows** | Native `libmpv` (Direct2D `ID2D1Bitmap1`) | Native binary + SHA-256 pinned `libmpv-2.dll` verified |
| **Android (Phone & TV)** | Media3 ExoPlayer (with Amlogic FRA settle guard) | Built via GitHub Actions (`build-android.yml`) |
| **Linux / Steam Deck** | Native `libmpv` + gamepad controls | Built via GitHub Actions (`build-desktop.yml`) |
| **macOS** | Native `libmpv` | Built via GitHub Actions (`build-desktop.yml`) |
| **iOS** | Pending upstream `nsh-platform-ios` | Waiting on NSH iOS platform crate |

## Obtainium (Android Updates)

1. Install [Obtainium](https://github.com/ImranR98/Obtainium).
2. Add an app with this repository URL: `https://github.com/legendary-cookie/remux-plus-client`
3. Enable **Include prereleases** if tracking nightly builds.

## Development

The app is Rust on [Native Shell](https://nsh.dev) (**NSH 0.9.0**, Rust nightly `>= 1.97`): `src/lib.rs` is the app, `nsh.json` names its root component, and native components live in `src/player/` (`mpv_win.rs`, `mpv_linux.rs`, `mpv_mac.rs`, `web.rs`, `exo.rs`) and `android/src`.

```sh
cargo +nightly test --lib --tests                    # 140 unit tests
cargo +nightly check --target wasm32-unknown-unknown --lib
nsh package --target web -o out/web                  # requires wasm-bindgen-cli 0.2.129 + clang
```

See [docs/ROADMAP.md](docs/ROADMAP.md) for the full peer benchmark and phased implementation roadmap. Upstream credit: forked from [lostb1t/remux-client](https://github.com/lostb1t/remux-client).
