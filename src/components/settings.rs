//! The settings, in a sheet opened from the avatar (Remux's `SettingsSheet`): pages one inside the
//! other, the way back to the one around it at the top.

use nsh_base::theme;
use nsh_core::prelude::*;
use nsh_icon_phosphor::Phosphor;

use crate::hooks::{self, server};
use crate::media::Library;
use crate::session;
use crate::settings::{DownloadQuality, SubtitleColor, SubtitleEdge, SubtitleHeight, SubtitleSize, SubtitleStyle};
use crate::ui::{self, FieldKind, Size, Variant};

/// The pages of the sheet.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
enum Page {
    #[default]
    Main,
    Account,
    QuickConnect,
    Password,
    Libraries,
    Playback,
    AutoSkip,
    MaxBitrate,
    SeekStep,
    DownloadQuality,
    SmartDownloads,
    CustomHeaders,
    Languages,
    SubtitleMode,
    SubtitleLanguage,
    SubtitleLook,
    SubtitleSize,
    SubtitleColor,
    SubtitleEdge,
    SubtitleHeight,
    AudioLanguage,
    MetadataLanguage,
    Layout,
    Screensaver,
    Appearance,
    ThemePreset,
    AccentPreset,
    FontFamily,
    FontScale,
    CornerStyle,
    CardDensity,
    HomeSections,
}

impl Page {
    fn title(self) -> &'static str {
        match self {
            Page::Main => "Settings",
            Page::Account => "User",
            Page::QuickConnect => "Quick Connect",
            Page::Password => "Password",
            Page::Libraries => "Library order",
            Page::Playback => "Playback",
            Page::AutoSkip => "Auto-skip segments",
            Page::MaxBitrate => "Max bitrate",
            Page::SeekStep => "Seek step",
            Page::DownloadQuality => "Download quality",
            Page::SmartDownloads => "Smart downloads",
            Page::CustomHeaders => "Custom HTTP headers",
            Page::Languages => "Audio & subtitles",
            Page::SubtitleMode => "Subtitles",
            Page::SubtitleLanguage => "Subtitle language",
            Page::SubtitleLook => "Subtitle appearance",
            Page::SubtitleSize => "Size",
            Page::SubtitleColor => "Color",
            Page::SubtitleEdge => "Edge",
            Page::SubtitleHeight => "Height",
            Page::AudioLanguage => "Audio language",
            Page::MetadataLanguage => "Titles and descriptions",
            Page::Layout => "Layout",
            Page::Screensaver => "Screensaver",
            Page::Appearance => "Appearance & themes",
            Page::ThemePreset => "Theme",
            Page::AccentPreset => "Accent color",
            Page::FontFamily => "Font family",
            Page::FontScale => "Font size",
            Page::CornerStyle => "Corner roundness",
            Page::CardDensity => "Card density",
            Page::HomeSections => "Home sections",
        }
    }
}

/// Whether the sheet is open.
#[derive(Clone, Copy, PartialEq, Default)]
struct Open(bool);

/// The way to the page shown: the first page first, each page opened from the one before it.
fn path() -> Signal<Vec<Page>> {
    global::<Vec<Page>>()
}

/// Opens the settings at their first page.
pub fn open_settings() {
    path().set(vec![Page::Main]);
    global::<Open>().set(Open(true));
}

/// Opens `page` over the one shown.
fn go(page: Page) {
    path().update(|path| path.push(page));
}

fn close() {
    global::<Open>().set(Open(false));
}

/// The settings sheet, once for the app: in the shell. Its pages slide in over each other, with
/// the way back in its header (`ui::sheet_pages`).
pub fn settings_host() -> impl IntoElement {
    let open = signal(false);
    // Both ways between what the app asks (`open_settings`) and what the sheet shows (its close
    // button, a swipe down).
    effect(move || open.set(global::<Open>().get().0));
    effect(move || {
        let shown = open.get();
        untracked(|| {
            if !shown && global::<Open>().get().0 {
                close();
            }
        });
    });
    ui::sheet_pages(open, path(), "Settings", |page: &Page| SharedString::from(page.title()), |page: &Page| page_of(*page))
}

/// What is on a page. A TV has no back button in the header, which a remote would have to go up
/// to: its way back is the first row.
fn page_of(page: Page) -> AnyElement {
    let before = untracked(|| path().with(|path| path.len().checked_sub(2).and_then(|at| path.get(at).copied())));
    view()
        .gap_4()
        .child((crate::ui::tokens::is_tv() && page != Page::Main).then(|| {
            let before = before.unwrap_or(Page::Main);
            ui::menu_group(vec![ui::menu_row(Some(Phosphor::CaretLeft), format!("Back to {}", before.title()), false, || {
                path().update(|path| {
                    path.pop();
                })
            })])
        }))
        .child(match page {
            Page::Main => main_page().into_element(),
            Page::Account => account_page().into_element(),
            Page::QuickConnect => quick_connect_page().into_element(),
            Page::Password => password_page().into_element(),
            Page::Libraries => libraries_page().into_element(),
            Page::Playback => playback_page().into_element(),
            Page::AutoSkip => auto_skip_page().into_element(),
            Page::MaxBitrate => max_bitrate_page().into_element(),
            Page::SeekStep => seek_step_page().into_element(),
            Page::DownloadQuality => download_quality_page().into_element(),
            Page::SmartDownloads => smart_downloads_page().into_element(),
            Page::CustomHeaders => custom_headers_page().into_element(),
            Page::Languages => languages_page().into_element(),
            Page::SubtitleMode => subtitle_mode_page().into_element(),
            Page::SubtitleLanguage => language_page(Which::Subtitles).into_element(),
            Page::SubtitleLook => subtitle_look_page().into_element(),
            Page::SubtitleSize => look_choices(&SubtitleSize::ALL, |size| size.name().to_owned(), |style| style.size, |style, size| style.size = size),
            Page::SubtitleColor => look_choices(&SubtitleColor::ALL, |color| color.name().to_owned(), |style| style.color, |style, color| style.color = color),
            Page::SubtitleEdge => look_choices(&SubtitleEdge::ALL, SubtitleEdge::name, |style| style.edge, |style, edge| style.edge = edge),
            Page::SubtitleHeight => look_choices(&SubtitleHeight::ALL, |height| height.name().to_owned(), |style| style.height, |style, height| style.height = height),
            Page::AudioLanguage => language_page(Which::Audio).into_element(),
            Page::MetadataLanguage => metadata_language_page().into_element(),
            Page::Layout => layout_page().into_element(),
            Page::Screensaver => screensaver_page().into_element(),
            Page::Appearance => appearance_page().into_element(),
            Page::ThemePreset => theme_preset_page().into_element(),
            Page::AccentPreset => accent_preset_page().into_element(),
            Page::FontFamily => font_family_page().into_element(),
            Page::FontScale => font_scale_page().into_element(),
            Page::CornerStyle => corner_style_page().into_element(),
            Page::CardDensity => card_density_page().into_element(),
            Page::HomeSections => home_sections_page().into_element(),
        })
        .into_element()
}

/// What happened to the last thing asked for: shown under it.
fn outcome(message: Signal<Option<String>>) -> impl IntoElement {
    when(move || message.get().is_some(), move || ui::menu_note(message.get().unwrap_or_default()))
}

fn main_page() -> impl IntoElement {
    let server = server();
    let username = server.username.clone();
    let admin_url = format!("{}/web/#/dashboard", server.address());
    let all_accounts = session::accounts();
    let has_multiple_accounts = all_accounts.len() > 1;
    let accounts: Vec<_> = all_accounts.into_iter().filter(|stored| !stored.is_account_of(&server.to_stored())).collect();
    view()
        .gap_4()
        .child(ui::menu_group(vec![ui::menu_row(Some(Phosphor::UserCircle), if username.is_empty() { "User".to_owned() } else { username }, true, || go(Page::Account))]))
        // The dashboard of a Remux server, for its administrators: the system's browser opens it.
        .child(when(
            || crate::account::is_remux() && crate::account::is_admin(),
            move || {
                let url = admin_url.clone();
                ui::menu_group(vec![ui::menu_row(Some(Phosphor::Gauge), "Admin dashboard", true, move || {
                    let _ = open_url(url.clone());
                })])
            },
        ))
        .child(dynamic(move || {
            let settings = crate::settings::settings();
            let header_count = settings.custom_headers.len();
            let headers_label = if header_count == 0 {
                "Custom HTTP headers".to_owned()
            } else {
                format!("Custom HTTP headers ({header_count})")
            };
            let rows = vec![
                ui::menu_row(Some(Phosphor::Palette), format!("Appearance: {}", settings.theme_preset.label()), true, || go(Page::Appearance)),
                ui::menu_row(Some(Phosphor::ClockCounterClockwise), "Watch history & stats", true, || {
                    close();
                    crate::nav::push(crate::nav::Route::HistoryAndStats);
                }),
                ui::menu_row(None, "Audio & subtitles", true, || go(Page::Languages)),
                ui::menu_row(None, "Playback", true, || go(Page::Playback)),
                ui::menu_row(None, "Library order", true, || go(Page::Libraries)),
                ui::menu_row(None, headers_label, true, || go(Page::CustomHeaders)),
                ui::menu_row(None, format!("Layout: {}", settings.layout.name()), true, || go(Page::Layout)),
                ui::menu_row(None, format!("Screensaver: {}", screensaver_label(settings.screensaver_minutes)), true, || go(Page::Screensaver)),
            ];
            ui::menu_group(rows).into_element()
        }))
        // The other accounts of this device, and a way to sign in as one that is not there yet.
        .child(ui::menu_heading("Accounts"))
        .child(ui::menu_group({
            let mut rows = Vec::new();
            if has_multiple_accounts {
                rows.push(ui::menu_row(Some(Phosphor::Users), "Switch profile", true, || {
                    close();
                    crate::pages::profiles::open_profile_picker();
                }));
            }
            rows.extend(accounts.into_iter().map(|stored| {
                let label = format!("{} · {}", stored.username, stored.name);
                ui::menu_row(Some(Phosphor::UserCircle), label, true, move || {
                    let stored = stored.clone();
                    spawn(async move {
                        if let Ok(true) = hooks::switch_account(stored).await {
                            close();
                        }
                    });
                })
            }));
            rows.push(ui::menu_row(Some(Phosphor::Plus), "Add account", false, || {
                close();
                hooks::sign_out();
            }));
            rows
        }))
        .child(ui::menu_note("Accounts that you signed in with stay here: sign in to one again without a password."))
        // The web has the browser's console instead.
        .child((!cfg!(target_arch = "wasm32")).then(log_row))
        .child(ui::text_button(Variant::Primary, Size::Regular, Phosphor::SignOut, "Log out", || {
            close();
            // The account stays in the list, with its token, to sign in to again.
            hooks::sign_out();
        }))
        // Which build this is, for whoever has to say.
        .child(
            text(format!("Remux Plus {} · NSH", crate::app_host::app_host().remux_version))
                .pt_2()
                .text_center()
                .text_size(px(13.0))
                .text_color(theme().muted_foreground),
        )
}

/// Sends the log of this run to the server, where someone can read it.
fn log_row() -> impl IntoElement {
    let message = signal(None::<String>);
    let busy = stored(false);
    view()
        .gap_2()
        .child(ui::menu_group(vec![ui::menu_row(Some(Phosphor::PaperPlaneTilt), "Send log to server", false, move || {
            if busy.with(|busy| *busy) {
                return;
            }
            busy.with(|busy| *busy = true);
            message.set(Some("Sending the log…".to_owned()));
            spawn(async move {
                let text = crate::log_text::text().await;
                let answer = server().upload_log(text).await;
                log::info!("send log: {:?}", answer.as_ref().map_err(|error| error.to_string()));
                busy.with(|busy| *busy = false);
                message.set(Some(match answer {
                    Ok(name) => format!("Sent to the server as {name}"),
                    Err(error) => format!("Could not send the log: {error}"),
                }));
            });
        })]))
        .child(outcome(message))
}

fn account_page() -> impl IntoElement {
    view()
        .gap_3()
        .child(ui::menu_group(vec![
            ui::menu_row(None, "Quick Connect", true, || go(Page::QuickConnect)),
            ui::menu_row(None, "Password", true, || go(Page::Password)),
        ]))
        .child(ui::menu_group(vec![ui::switch_row(
            "Profile picker on launch",
            || crate::settings::settings().profile_picker_on_launch,
            |on| crate::settings::update(|settings| settings.profile_picker_on_launch = on),
        )]))
        .child(ui::menu_note("Shows the \"Who's watching?\" profile picker at launch when more than one account is saved on this device."))
}

/// Signs another device in as this user, with the code it shows.
fn quick_connect_page() -> impl IntoElement {
    let code = signal(String::new());
    let message = signal(None::<String>);
    let authorize = move || {
        let wanted = code.get_untracked().trim().to_owned();
        if wanted.is_empty() {
            return;
        }
        spawn(async move {
            match server().authorize_quick_connect(&wanted).await {
                Ok(()) => {
                    code.set(String::new());
                    message.set(Some("The other device is signed in.".into()));
                }
                Err(error) => message.set(Some(error.to_string())),
            }
        });
    };
    view()
        .gap_3()
        .child(ui::menu_note("This user will be authenticated to the other device."))
        .child(ui::field(code, "Quick Connect code", move |_| authorize()))
        .child(ui::text_button(Variant::Primary, Size::Regular, Phosphor::Check, "Authorize", authorize))
        .child(outcome(message))
}

/// Changes the password; the server signs the user out everywhere afterwards.
fn password_page() -> impl IntoElement {
    let current = signal(String::new());
    let new = signal(String::new());
    let confirm = signal(String::new());
    let message = signal(None::<String>);
    let (current_field, new_field, confirm_field) = (element_ref(), element_ref(), element_ref());
    let save = move || {
        let (old, wanted, again) = (current.get_untracked(), new.get_untracked(), confirm.get_untracked());
        if wanted.is_empty() || wanted != again {
            message.set(Some("The passwords do not match.".into()));
            return;
        }
        spawn(async move {
            match server().change_password(&old, &wanted).await {
                Ok(()) => {
                    close();
                    hooks::sign_out();
                }
                Err(error) => message.set(Some(error.to_string())),
            }
        });
    };
    view()
        .gap_3()
        .child(ui::field_then(FieldKind::Password, current, "Current password", current_field, new_field))
        .child(ui::field_then(FieldKind::Password, new, "New password", new_field, confirm_field))
        .child(ui::field_named(FieldKind::Password, confirm, "Confirm new password", move |_| save(), confirm_field))
        .child(ui::menu_note("Changes the password of your account on the server. You are signed out afterwards, on every device."))
        .child(ui::text_button(Variant::Primary, Size::Regular, Phosphor::Check, "Change password", save))
        .child(outcome(message))
}

/// The order of the libraries on Home and in Media: a library moved up or down is saved at once.
/// (Remux drags a row; buttons work with a remote and a screen reader too.)
fn libraries_page() -> impl IntoElement {
    let libraries = signal(Vec::<Library>::new());
    let forced = signal(false);
    let message = signal(None::<String>);
    spawn(async move {
        let server = server();
        forced.set(server.library_order_forced().await);
        match server.libraries().await {
            Ok(list) => libraries.set(list.into_iter().filter(|library| !library.live_tv).collect()),
            Err(error) => message.set(Some(format!("Could not load the libraries: {error}"))),
        }
    });
    let shift = move |from: usize, to: usize| {
        let before = libraries.get_untracked();
        let mut list = before.clone();
        let moved = list.remove(from);
        list.insert(to, moved);
        libraries.set(list.clone());
        spawn(async move {
            let order: Vec<_> = list.iter().map(|library| library.id).collect();
            match server().set_library_order(&order).await {
                Ok(true) => message.set(None),
                // The server decides: what it shows is what stays.
                Ok(false) => {
                    forced.set(true);
                    libraries.set(before);
                }
                Err(error) => {
                    libraries.set(before);
                    message.set(Some(format!("Could not save the order: {error}")));
                }
            }
        });
    };
    view()
        .gap_3()
        .child(when(move || forced.get(), || ui::menu_note("The order of the libraries is set by the server, for everyone.")))
        .child(outcome(message))
        .child(dynamic(move || {
            let list = libraries.get();
            let last = list.len().saturating_sub(1);
            let locked = forced.get();
            ui::menu_group(
                list.into_iter()
                    .enumerate()
                    .map(|(at, library)| {
                        view()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .px_4()
                            .py_2()
                            .min_h(px(56.0))
                            .child(text(library.name).flex_1().text_size(px(17.0)).number_of_lines(1).text_color(theme().foreground))
                            .child((!locked && at > 0).then(|| ui::icon_button(Size::Regular, Phosphor::CaretUp, "Move up", move || shift(at, at - 1))))
                            .child((!locked && at < last).then(|| ui::icon_button(Size::Regular, Phosphor::CaretDown, "Move down", move || shift(at, at + 1))))
                            .into_element()
                    })
                    .collect(),
            )
            .into_element()
        }))
}

fn auto_skip_summary(settings: &crate::settings::Settings) -> String {
    let mut active = Vec::new();
    if settings.auto_skip_intro {
        active.push("Intro");
    }
    if settings.auto_skip_recap {
        active.push("Recap");
    }
    if settings.auto_skip_outro {
        active.push("Credits");
    }
    if settings.auto_skip_commercial {
        active.push("Ads");
    }
    if active.is_empty() {
        "Off".to_owned()
    } else {
        active.join(", ")
    }
}

fn max_bitrate_label(mbps: Option<u32>) -> String {
    match mbps {
        None => "Auto".to_owned(),
        Some(n) => format!("{n} Mbps"),
    }
}

fn screensaver_label(minutes: Option<u32>) -> String {
    match minutes {
        None | Some(0) => "Off".to_owned(),
        Some(n) => format!("{n} min"),
    }
}

fn smart_downloads_label(count: u32) -> String {
    match count {
        0 => "Off".to_owned(),
        1 => "Next 1 episode".to_owned(),
        n => format!("Next {n} episodes"),
    }
}

fn playback_page() -> impl IntoElement {
    let hdr = crate::capabilities::display_hdr();
    view()
        .gap_3()
        .child(ui::menu_group(vec![
            ui::switch_row(
                "Auto-play best version",
                || crate::settings::settings().auto_play_best,
                |on| crate::settings::update(|settings| settings.auto_play_best = on),
            ),
            ui::switch_row(
                "Automatic stream failover",
                || crate::settings::settings().auto_failover,
                |on| crate::settings::update(|settings| settings.auto_failover = on),
            ),
            ui::switch_row(
                "Stats for Nerds",
                || crate::settings::settings().stats_overlay,
                |on| crate::settings::update(|settings| settings.stats_overlay = on),
            ),
        ]))
        .child(ui::menu_note("Auto-play immediately starts the top-ranked (or binge-matched) version. Failover tries the next version in the queue if playback fails."))
        .child(dynamic(|| {
            let settings = crate::settings::settings();
            ui::menu_group(vec![
                ui::menu_row(None, format!("Auto-skip segments: {}", auto_skip_summary(&settings)), true, || go(Page::AutoSkip)),
                ui::menu_row(None, format!("Max bitrate: {}", max_bitrate_label(settings.max_bitrate_mbps)), true, || go(Page::MaxBitrate)),
                ui::menu_row(None, format!("Seek step: {} s", settings.seek_step_secs), true, || go(Page::SeekStep)),
            ])
            .into_element()
        }))
        // HDR as HDR, where the screen shows it.
        .child(hdr.screen_shows_hdr().then(|| {
            view()
                .gap_3()
                .child(ui::menu_group(vec![ui::switch_row(
                    "HDR",
                    || !crate::settings::settings().hdr_off,
                    |on| crate::settings::update(|settings| settings.hdr_off = !on),
                )]))
                .child(ui::menu_note("Off, the server makes HDR titles SDR for this device."))
        }))
        // Android: Dolby passthrough and display refresh-rate matching.
        .child(cfg!(target_os = "android").then(|| {
            view()
                .gap_3()
                .child(ui::menu_group(vec![
                    ui::switch_row(
                        "Audio passthrough",
                        || !crate::settings::settings().passthrough_off,
                        |on| crate::settings::update(|settings| settings.passthrough_off = !on),
                    ),
                    ui::switch_row(
                        "Match display frame rate",
                        || crate::settings::settings().match_frame_rate,
                        |on| crate::settings::update(|settings| settings.match_frame_rate = on),
                    ),
                ]))
                .child(ui::menu_note(
                    "Audio passthrough sends Dolby audio to your receiver or TV as it is (turn it off to control volume here). Match display frame rate switches your TV's refresh rate to match the video on Android 11+.",
                ))
        }))
        // Downloads: quality preset, smart downloads, and mobile-data toggle (Android).
        .child(crate::downloads::available().then(|| {
            view()
                .gap_3()
                .child(ui::menu_heading("Downloads"))
                .child(dynamic(|| {
                    let settings = crate::settings::settings();
                    let mut rows = vec![
                        ui::menu_row(
                            None,
                            format!("Download quality: {}", settings.download_quality.label()),
                            true,
                            || go(Page::DownloadQuality),
                        ),
                        ui::menu_row(
                            None,
                            format!("Smart downloads: {}", smart_downloads_label(settings.smart_download_next_episodes)),
                            true,
                            || go(Page::SmartDownloads),
                        ),
                        ui::switch_row(
                            "Auto-delete watched downloads",
                            || crate::settings::settings().auto_delete_watched_downloads,
                            |on| crate::settings::update(|settings| settings.auto_delete_watched_downloads = on),
                        ),
                    ];
                    if cfg!(target_os = "android") {
                        rows.push(ui::switch_row(
                            "Download over mobile data",
                            || crate::settings::settings().downloads_on_mobile_data,
                            |on| crate::settings::update(|settings| settings.downloads_on_mobile_data = on),
                        ));
                    }
                    ui::menu_group(rows).into_element()
                }))
                .child(ui::menu_note(
                    "Choose original quality or a smaller transcoded cap for new downloads, auto-remove finished files, and pre-download upcoming episodes.",
                ))
        }))
        .child(when(
            crate::account::is_remux,
            || {
                view()
                    .gap_3()
                    .child(ui::menu_group(vec![ui::switch_row(
                        "Automatic quality",
                        || crate::settings::settings().auto_quality,
                        |on| crate::settings::update(|settings| settings.auto_quality = on),
                    )]))
                    .child(ui::menu_note("Picks the versions of a title that fit the connection, by the speed measured to the server."))
                    // What was measured, and measuring again (Remux's).
                    .child(ui::menu_group(vec![ui::menu_row(
                        Some(Phosphor::Gauge),
                        move || {
                            SharedString::from(if crate::profile::measuring() {
                                "Measuring…".to_owned()
                            } else {
                                "Measure again".to_owned()
                            })
                        },
                        false,
                        || {
                            if !crate::profile::measuring() {
                                crate::profile::retest();
                            }
                        },
                    )]))
                    .child(ui::menu_note(move || {
                        SharedString::from(match (crate::profile::speed(), crate::profile::latency()) {
                            (Some(bits), Some(ms)) => format!("Connection to the server: {:.0} Mbit/s · {ms} ms", bits as f64 / 1_000_000.0),
                            (Some(bits), None) => format!("Connection to the server: {:.0} Mbit/s", bits as f64 / 1_000_000.0),
                            _ => "Connection to the server: not measured yet".to_owned(),
                        })
                    }))
            },
        ))
        .child(text(hdr.describe()).text_center().text_size(px(13.0)).text_color(theme().muted_foreground))
}

fn auto_skip_page() -> impl IntoElement {
    view()
        .gap_3()
        .child(ui::menu_group(vec![
            ui::switch_row(
                "Skip intros",
                || crate::settings::settings().auto_skip_intro,
                |on| crate::settings::update(|settings| settings.auto_skip_intro = on),
            ),
            ui::switch_row(
                "Skip recaps",
                || crate::settings::settings().auto_skip_recap,
                |on| crate::settings::update(|settings| settings.auto_skip_recap = on),
            ),
            ui::switch_row(
                "Skip credits",
                || crate::settings::settings().auto_skip_outro,
                |on| crate::settings::update(|settings| settings.auto_skip_outro = on),
            ),
            ui::switch_row(
                "Skip ads",
                || crate::settings::settings().auto_skip_commercial,
                |on| crate::settings::update(|settings| settings.auto_skip_commercial = on),
            ),
        ]))
        .child(ui::menu_note("Automatically jumps past marked segments once per playback. Seeking back into a skipped segment will not skip it again."))
}

fn max_bitrate_page() -> impl IntoElement {
    const OPTIONS: [Option<u32>; 7] = [None, Some(60), Some(40), Some(20), Some(12), Some(8), Some(4)];
    view()
        .gap_3()
        .child(dynamic(|| {
            let current = crate::settings::settings().max_bitrate_mbps;
            ui::menu_group(
                OPTIONS
                    .into_iter()
                    .map(|choice| {
                        ui::menu_choice_checked(max_bitrate_label(choice), None, choice == current, move || {
                            crate::settings::update(|settings| settings.max_bitrate_mbps = choice);
                        })
                    })
                    .collect(),
            )
            .into_element()
        }))
        .child(ui::menu_note("Caps the maximum streaming bitrate requested from the server. Auto allows up to 120 Mbps for full-quality Direct Play."))
}

fn seek_step_page() -> impl IntoElement {
    const OPTIONS: [u32; 4] = [5, 10, 15, 30];
    view()
        .gap_3()
        .child(dynamic(|| {
            let current = crate::settings::settings().seek_step_secs;
            ui::menu_group(
                OPTIONS
                    .into_iter()
                    .map(|secs| {
                        ui::menu_choice_checked(format!("{secs} seconds"), None, secs == current, move || {
                            crate::settings::update(|settings| settings.seek_step_secs = secs);
                        })
                    })
                    .collect(),
            )
            .into_element()
        }))
        .child(ui::menu_note("How far left/right keys, rewind/fast-forward, and double-tap seek jump backward or forward."))
}

fn download_quality_page() -> impl IntoElement {
    view()
        .gap_3()
        .child(dynamic(|| {
            let current = crate::settings::settings().download_quality;
            ui::menu_group(
                DownloadQuality::ALL
                    .into_iter()
                    .map(|choice| {
                        ui::menu_choice_checked(choice.label(), None, choice == current, move || {
                            crate::settings::update(|settings| settings.download_quality = choice);
                        })
                    })
                    .collect(),
            )
            .into_element()
        }))
        .child(ui::menu_note("Original downloads the untouched file. Lower presets ask the server to transcode into a smaller MP4. Applies to new downloads."))
}

fn smart_downloads_page() -> impl IntoElement {
    const OPTIONS: [u32; 4] = [0, 1, 3, 5];
    view()
        .gap_3()
        .child(dynamic(|| {
            let current = crate::settings::settings().smart_download_next_episodes;
            ui::menu_group(
                OPTIONS
                    .into_iter()
                    .map(|count| {
                        ui::menu_choice_checked(smart_downloads_label(count), None, count == current, move || {
                            crate::settings::update(|settings| settings.smart_download_next_episodes = count);
                        })
                    })
                    .collect(),
            )
            .into_element()
        }))
        .child(ui::menu_note("Automatically queues upcoming unwatched episodes of the current show whenever you finish an episode."))
}

fn custom_headers_page() -> impl IntoElement {
    let name = signal(String::new());
    let value = signal(String::new());
    let message = signal(None::<String>);
    let (name_field, value_field) = (element_ref(), element_ref());
    let add = move || {
        let candidate = vec![(name.get_untracked(), value.get_untracked())];
        let sanitized = crate::sdks::sanitize_custom_headers(&candidate);
        let Some((clean_name, clean_value)) = sanitized.into_iter().next() else {
            message.set(Some("Enter a valid RFC header name and value (auth and transport headers cannot be overridden).".to_owned()));
            return;
        };
        let bound_origin = crate::sdks::normalize_origin(&server().address());
        crate::settings::update(|settings| {
            settings.custom_headers.retain(|(existing, _)| !existing.eq_ignore_ascii_case(&clean_name));
            settings.custom_headers.push((clean_name, clean_value));
            settings.custom_headers_origin = bound_origin;
        });
        name.set(String::new());
        value.set(String::new());
        message.set(None);
    };
    view()
        .gap_3()
        .child(ui::menu_note("Extra HTTP headers sent on API requests (for Cloudflare Access, Pangolin, or reverse proxies)."))
        .child(ui::menu_note(move || {
            let current = crate::settings::settings();
            SharedString::from(match current.custom_headers_origin {
                Some(origin) => format!("Bound to server origin: {origin}"),
                None => match crate::sdks::normalize_origin(&server().address()) {
                    Some(origin) => format!("Will bind to current server origin: {origin}"),
                    None => "No bound server origin.".to_owned(),
                },
            })
        }))
        .child(dynamic(move || {
            let headers = crate::settings::settings().custom_headers;
            if headers.is_empty() {
                return ui::menu_note("No custom headers configured.").into_element();
            }
            ui::menu_group(
                headers
                    .into_iter()
                    .enumerate()
                    .map(|(idx, (k, v))| {
                        view()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .px_4()
                            .py_2()
                            .min_h(px(56.0))
                            .child(
                                view()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .child(text(k).number_of_lines(1).text_size(px(16.0)).font_weight(FontWeight::SEMIBOLD).text_color(theme().foreground))
                                    .child(text(v).number_of_lines(1).text_size(px(13.0)).text_color(theme().muted_foreground)),
                            )
                            .child(ui::icon_button(Size::Regular, Phosphor::Trash, "Remove header", move || {
                                crate::settings::update(|settings| {
                                    if idx < settings.custom_headers.len() {
                                        settings.custom_headers.remove(idx);
                                    }
                                    if settings.custom_headers.is_empty() {
                                        settings.custom_headers_origin = None;
                                    }
                                });
                            }))
                            .into_element()
                    })
                    .collect(),
            )
            .into_element()
        }))
        .child(ui::field_then(FieldKind::Text, name, "Header name (e.g. CF-Access-Client-Id)", name_field, value_field))
        .child(ui::field_named(FieldKind::Text, value, "Header value", move |_| add(), value_field))
        .child(ui::text_button(Variant::Primary, Size::Regular, Phosphor::Plus, "Add header", add))
        .child(outcome(message))
}

/// How a language is picked and saved: audio and subtitles by the three-letter code the files of a
/// title name theirs with, titles by the two-letter tag.
#[derive(Clone, Copy, PartialEq)]
enum Code {
    Three,
    Two,
}

impl Code {
    fn of(self, culture: &crate::account::Language) -> &str {
        match self {
            Code::Three => &culture.three,
            Code::Two => &culture.two,
        }
    }
}

/// The name of a language by its code, or the code as it is while the names have not come.
fn language_name(cultures: &[crate::account::Language], code: Option<&str>, by: Code, unset: &str) -> String {
    match code.filter(|code| !code.is_empty()) {
        None => unset.to_owned(),
        Some(code) => cultures
            .iter()
            .find(|culture| by.of(culture).eq_ignore_ascii_case(code))
            .map_or_else(|| code.to_owned(), |culture| culture.name.clone()),
    }
}

fn subtitle_mode_name(mode: &crate::sdks::SubtitleMode) -> &'static str {
    use crate::sdks::SubtitleMode::*;
    match mode {
        Default => "Default",
        Always => "Always",
        OnlyForced => "Only forced",
        None => "None",
        Smart => "Smart",
    }
}

fn subtitle_mode_detail(mode: &crate::sdks::SubtitleMode) -> &'static str {
    use crate::sdks::SubtitleMode::*;
    match mode {
        Default => "The title's own default: the subtitles it marks as default or forced.",
        Always => "Always show subtitles, in your language where there are some.",
        OnlyForced => "Only the subtitles that translate foreign speech.",
        None => "Never show subtitles on their own.",
        Smart => "Subtitles only when the audio is not in your language.",
    }
}

/// What went wrong loading or saving the settings, where it happened.
fn problem() -> impl IntoElement {
    when(|| crate::account::problem().is_some(), || ui::menu_note(|| SharedString::from(crate::account::problem().unwrap_or_default())))
}

/// Audio and subtitles: what the server picks as a title starts (the person can still change it
/// in the player).
fn languages_page() -> impl IntoElement {
    use crate::account::{self, config};
    account::load_if_missing();
    let flag = |label: &'static str, read: fn(&crate::sdks::UserConfiguration) -> bool, write: fn(&mut crate::sdks::UserConfiguration, bool)| {
        ui::switch_row(label, move || config().as_ref().is_some_and(read), move |on| account::change(|config| write(config, on)))
    };
    view()
        .gap_3()
        .child(problem())
        .child(dynamic(move || {
            let current = config();
            let languages = account::languages();
            let mode = current.as_ref().map(|config| config.subtitle_mode.clone()).unwrap_or_default();
            let subtitles = current.as_ref().and_then(|config| config.subtitle_language_preference.clone());
            let audio = current.as_ref().and_then(|config| config.audio_language_preference.clone());
            ui::menu_group(vec![
                ui::menu_row(None, format!("Subtitles: {}", subtitle_mode_name(&mode)), true, || go(Page::SubtitleMode)),
                ui::menu_row(None, format!("Subtitle language: {}", language_name(&languages, subtitles.as_deref(), Code::Three, "Automatic")), true, || go(Page::SubtitleLanguage)),
                ui::menu_row(None, format!("Audio language: {}", language_name(&languages, audio.as_deref(), Code::Three, "Automatic")), true, || go(Page::AudioLanguage)),
            ])
            .into_element()
        }))
        .child(ui::menu_group(vec![ui::menu_row(None, "Subtitle appearance", true, || go(Page::SubtitleLook))]))
        .child(ui::menu_group(vec![
            flag("Play the default audio track", |c| c.play_default_audio_track, |c, on| c.play_default_audio_track = on),
            flag("Remember my audio choice", |c| c.remember_audio_selections, |c, on| c.remember_audio_selections = on),
            flag("Remember my subtitle choice", |c| c.remember_subtitle_selections, |c, on| c.remember_subtitle_selections = on),
        ]))
        .child(ui::menu_note("Remembered choices carry over to the next episode of a show. These settings are kept on the server, for every device you sign in on."))
        .child(when(
            crate::account::is_remux,
            move || ui::menu_group(vec![ui::menu_row(None, "Titles and descriptions", true, || go(Page::MetadataLanguage))]),
        ))
}

/// The subtitles' look: a sample over a picture, and what sets it, each on a page of its own (with
/// the sample at the top too).
fn subtitle_look_page() -> impl IntoElement {
    view()
        .gap_3()
        .child(subtitle_preview())
        .child(dynamic(|| {
            let style = crate::settings::settings().subtitles;
            ui::menu_group(vec![
                ui::menu_row(None, format!("Size: {}", style.size.name()), true, || go(Page::SubtitleSize)),
                ui::menu_row(None, format!("Color: {}", style.color.name()), true, || go(Page::SubtitleColor)),
                ui::menu_row(None, format!("Edge: {}", style.edge.name()), true, || go(Page::SubtitleEdge)),
                ui::menu_row(None, format!("Height: {}", style.height.name()), true, || go(Page::SubtitleHeight)),
            ])
            .into_element()
        }))
        .child(ui::menu_note("For subtitles that are text. Picture subtitles (such as Blu-ray's) keep their own look. Kept on this device."))
        .child(ui::text_button(Variant::Secondary, Size::Regular, Phosphor::ArrowCounterClockwise, "Reset to default", || {
            crate::settings::update(|settings| settings.subtitles = SubtitleStyle::default());
        }))
}

/// One part of the subtitles' look to pick, under the sample.
fn look_choices<T: Copy + PartialEq + 'static>(
    all: &'static [T],
    name: fn(T) -> String,
    read: fn(&SubtitleStyle) -> T,
    write: fn(&mut SubtitleStyle, T),
) -> AnyElement {
    view()
        .gap_3()
        .child(subtitle_preview())
        .child(dynamic(move || {
            let current = read(&crate::settings::settings().subtitles);
            ui::menu_group(
                all.iter()
                    .map(|&choice| ui::menu_choice_checked(name(choice), None, choice == current, move || crate::settings::update(|settings| write(&mut settings.subtitles, choice))))
                    .collect(),
            )
            .into_element()
        }))
        .into_element()
}

/// The layout: Automatic, Standard or TV, which the app takes as it starts. What Automatic makes
/// of this screen, and what shows now.
fn layout_page() -> impl IntoElement {
    let screens = crate::screen::screens();
    let found = if cfg!(target_arch = "wasm32") {
        "A browser does not say how large the screen is: on a TV, choose TV.".to_owned()
    } else if screens.is_empty() {
        "This screen does not say how large it is.".to_owned()
    } else {
        let names: Vec<String> = screens.iter().map(crate::screen::Screen::describe).collect();
        format!("This screen: {}.", names.join(", "))
    };
    let now = if crate::ui::tokens::is_tv() { "the TV layout" } else { "the standard layout" };
    view()
        .gap_3()
        .child(dynamic(|| {
            let current = crate::settings::settings().layout;
            ui::menu_group(
                crate::settings::Layout::ALL
                    .iter()
                    .map(|&layout| ui::menu_choice_checked(layout.name(), None, layout == current, move || crate::settings::update(|settings| settings.layout = layout)))
                    .collect(),
            )
            .into_element()
        }))
        .child(ui::menu_note(format!(
            "Standard follows the window: a phone's, a tablet's, a desktop's. TV is for a TV with a remote: larger, and hard to use on a phone. Automatic takes the TV layout on an Android TV, in Steam's Game Mode, and on a screen of 40 inches or more or one named a TV. {found} Remux shows {now} now. A change takes effect after a restart: close Remux completely and open it again."
        )))
}

fn screensaver_page() -> impl IntoElement {
    const OPTIONS: [Option<u32>; 5] = [None, Some(5), Some(10), Some(15), Some(30)];
    view()
        .gap_3()
        .child(dynamic(|| {
            let current = crate::settings::settings().screensaver_minutes;
            ui::menu_group(
                OPTIONS
                    .into_iter()
                    .map(|choice| {
                        let label = match choice {
                            None => "Off".to_owned(),
                            Some(n) => format!("{n} minutes"),
                        };
                        ui::menu_choice_checked(label, None, choice == current, move || {
                            crate::settings::update(|settings| settings.screensaver_minutes = choice);
                        })
                    })
                    .collect(),
            )
            .into_element()
        }))
        .child(ui::menu_note("Dims the screen into a slideshow of Home backdrops after being idle. Suppressed while watching video; press any key or tap to wake."))
}

/// A sample subtitle over a still of a film, in the look of the settings, as large as in the
/// player (the sample is as wide as the sheet, a player as the screen).
fn subtitle_preview() -> impl IntoElement {
    let tv = crate::ui::tokens::is_tv();
    view()
        .h(px(if tv { 200.0 } else { 180.0 }))
        .rounded(px(26.0))
        .overflow_hidden()
        .bg(crate::ui::tokens::preview_backdrop())
        .child(dynamic(move || {
            let style = crate::settings::settings().subtitles;
            view()
                .absolute()
                .left_0()
                .right_0()
                .bottom(px(crate::components::subtitle_bottom(style) / 2.0))
                .items_center()
                .px_4()
                .child(crate::components::subtitle_text("This is how subtitles look.", style))
                .into_element()
        }))
}

/// When subtitles show.
fn subtitle_mode_page() -> impl IntoElement {
    use crate::sdks::SubtitleMode;
    view().gap_3().child(problem()).child(dynamic(move || {
        let current = crate::account::config().map(|config| config.subtitle_mode).unwrap_or_default();
        ui::menu_group(
            [SubtitleMode::Default, SubtitleMode::Smart, SubtitleMode::Always, SubtitleMode::OnlyForced, SubtitleMode::None]
                .into_iter()
                .map(|mode| {
                    let chosen = mode.to_string() == current.to_string();
                    let wanted = mode.clone();
                    ui::menu_choice_checked(subtitle_mode_name(&mode), Some(subtitle_mode_detail(&mode).to_owned()), chosen, move || {
                        let wanted = wanted.clone();
                        crate::account::change(move |config| config.subtitle_mode = wanted);
                    })
                })
                .collect(),
        )
        .into_element()
    }))
}

#[derive(Clone, Copy)]
enum Which {
    Subtitles,
    Audio,
}

/// A list of languages to pick one from, `unset` (the server's own choice) first.
fn language_choices(unset: &'static str, current: Option<String>, by: Code, choose: impl Fn(Option<String>) + Clone + 'static) -> AnyElement {
    let current = current.filter(|code| !code.is_empty());
    let mut rows = vec![ui::menu_choice_checked(unset, None, current.is_none(), {
        let choose = choose.clone();
        move || choose(None)
    })];
    rows.extend(crate::account::languages().into_iter().map(|language| {
        let code = by.of(&language).to_owned();
        let chosen = current.as_deref().is_some_and(|current| current.eq_ignore_ascii_case(&code));
        let choose = choose.clone();
        ui::menu_choice_checked(language.name, None, chosen, move || choose(Some(code.clone())))
    }));
    ui::menu_group(rows).into_element()
}

/// The language of the subtitles or of the audio that is picked first; automatic leaves it to the
/// title.
fn language_page(which: Which) -> impl IntoElement {
    view().gap_3().child(problem()).child(dynamic(move || {
        let current = crate::account::config().and_then(|config| match which {
            Which::Subtitles => config.subtitle_language_preference,
            Which::Audio => config.audio_language_preference,
        });
        language_choices("Automatic", current, Code::Three, move |code| {
            crate::account::change(move |config| match which {
                Which::Subtitles => config.subtitle_language_preference = code,
                Which::Audio => config.audio_language_preference = code,
            })
        })
    }))
}

/// The language the titles, descriptions and genres are shown in (Remux): by default the
/// server's own.
fn metadata_language_page() -> impl IntoElement {
    use crate::sdks::{MetadataLanguage, UserConfigurationRemux};
    view()
        .gap_3()
        .child(problem())
        .child(dynamic(move || {
            let current = crate::account::config().and_then(|config| config.remux).and_then(|remux| remux.metadata_language).map(|language| language.to_string());
            language_choices("Server default", current, Code::Two, |code| {
                crate::account::change(move |config| {
                    let language = code.as_deref().and_then(|code| code.parse::<MetadataLanguage>().ok());
                    config.remux.get_or_insert_with(UserConfigurationRemux::default).metadata_language = language;
                })
            })
        }))
        .child(ui::menu_note("The language of titles, descriptions and genres. Titles come back in it as you open them again."))
}

fn appearance_page() -> impl IntoElement {
    view()
        .gap_3()
        .child(dynamic(|| {
            let s = crate::settings::settings();
            ui::menu_group(vec![
                ui::menu_row(Some(Phosphor::Palette), format!("Theme: {}", s.theme_preset.label()), true, || go(Page::ThemePreset)),
                ui::menu_row(Some(Phosphor::PaintBrush), format!("Accent: {}", s.accent_preset.label()), true, || go(Page::AccentPreset)),
                ui::menu_row(Some(Phosphor::TextAa), format!("Font: {}", s.font_family.label()), true, || go(Page::FontFamily)),
                ui::menu_row(Some(Phosphor::TextT), format!("Font size: {}", s.font_scale.label()), true, || go(Page::FontScale)),
                ui::menu_row(Some(Phosphor::CornersOut), format!("Corners: {}", s.corner_style.label()), true, || go(Page::CornerStyle)),
                ui::menu_row(Some(Phosphor::SquaresFour), format!("Card density: {}", s.card_density.label()), true, || go(Page::CardDensity)),
                ui::menu_row(Some(Phosphor::Rows), "Home screen sections", true, || go(Page::HomeSections)),
            ])
            .into_element()
        }))
        .child(ui::menu_note("Themes, accents, fonts, and corner radius apply immediately across every screen."))
}

fn theme_preset_page() -> impl IntoElement {
    use crate::ui::themes::ThemePreset;
    view().gap_3().child(dynamic(|| {
        let current = crate::settings::settings().theme_preset;
        ui::menu_group(
            ThemePreset::ALL
                .into_iter()
                .map(|preset| {
                    ui::menu_choice_checked(
                        preset.label(),
                        Some(preset.description().to_owned()),
                        current == preset,
                        move || {
                            crate::settings::update(|s| s.theme_preset = preset);
                        },
                    )
                })
                .collect(),
        )
        .into_element()
    }))
}

fn accent_preset_page() -> impl IntoElement {
    use crate::ui::themes::AccentPreset;
    view().gap_3().child(dynamic(|| {
        let current = crate::settings::settings().accent_preset;
        ui::menu_group(
            AccentPreset::ALL
                .into_iter()
                .map(|accent| {
                    ui::menu_choice_checked(accent.label(), None, current == accent, move || {
                        crate::settings::update(|s| s.accent_preset = accent);
                    })
                })
                .collect(),
        )
        .into_element()
    }))
}

fn font_family_page() -> impl IntoElement {
    use crate::ui::themes::FontFamily;
    view().gap_3().child(dynamic(|| {
        let current = crate::settings::settings().font_family;
        ui::menu_group(
            FontFamily::ALL
                .into_iter()
                .map(|family| {
                    ui::menu_choice_checked(family.label(), None, current == family, move || {
                        crate::settings::update(|s| s.font_family = family);
                    })
                })
                .collect(),
        )
        .into_element()
    }))
}

fn font_scale_page() -> impl IntoElement {
    use crate::ui::themes::FontScale;
    view().gap_3().child(dynamic(|| {
        let current = crate::settings::settings().font_scale;
        ui::menu_group(
            FontScale::ALL
                .into_iter()
                .map(|scale| {
                    ui::menu_choice_checked(scale.label(), None, current == scale, move || {
                        crate::settings::update(|s| s.font_scale = scale);
                    })
                })
                .collect(),
        )
        .into_element()
    }))
}

fn corner_style_page() -> impl IntoElement {
    use crate::ui::themes::CornerStyle;
    view().gap_3().child(dynamic(|| {
        let current = crate::settings::settings().corner_style;
        ui::menu_group(
            CornerStyle::ALL
                .into_iter()
                .map(|corner| {
                    ui::menu_choice_checked(corner.label(), None, current == corner, move || {
                        crate::settings::update(|s| s.corner_style = corner);
                    })
                })
                .collect(),
        )
        .into_element()
    }))
}

fn card_density_page() -> impl IntoElement {
    use crate::ui::themes::CardDensity;
    view().gap_3().child(dynamic(|| {
        let current = crate::settings::settings().card_density;
        ui::menu_group(
            CardDensity::ALL
                .into_iter()
                .map(|density| {
                    ui::menu_choice_checked(density.label(), None, current == density, move || {
                        crate::settings::update(|s| s.card_density = density);
                    })
                })
                .collect(),
        )
        .into_element()
    }))
}

fn home_sections_page() -> impl IntoElement {
    view()
        .gap_3()
        .child(ui::menu_group(vec![
            ui::switch_row(
                "Featured hero banner",
                || crate::settings::settings().show_home_hero,
                |on| crate::settings::update(|s| s.show_home_hero = on),
            ),
            ui::switch_row(
                "Continue watching",
                || crate::settings::settings().show_home_continue_watching,
                |on| crate::settings::update(|s| s.show_home_continue_watching = on),
            ),
            ui::switch_row(
                "Recommended for you",
                || crate::settings::settings().show_home_recommendations,
                |on| crate::settings::update(|s| s.show_home_recommendations = on),
            ),
            ui::switch_row(
                "Watch history row",
                || crate::settings::settings().show_home_watch_history,
                |on| crate::settings::update(|s| s.show_home_watch_history = on),
            ),
            ui::switch_row(
                "Streaming service hubs",
                || crate::settings::settings().show_streaming_hubs,
                |on| crate::settings::update(|s| s.show_streaming_hubs = on),
            ),
        ]))
        .child(ui::menu_note("Customize which sections appear on Home and Discover, inspired by Moonfin and Jellyfin Home Screen Sections."))
}
