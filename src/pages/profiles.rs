//! Full-screen household profile picker ("Who's watching?"), D-pad-first for living-room TVs.

use nsh_base::{avatar, button, theme};
use nsh_core::keyboard::KeyEvent;
use nsh_core::prelude::*;
use nsh_icon::icon;
use nsh_icon_phosphor::Phosphor;

use crate::hooks;
use crate::session;
use crate::ui::{self, Size, Variant, tokens::{avatar as avatar_color, is_tv, motion}};

/// Whether the profile picker is currently shown over the shell.
#[derive(Clone, Copy, Default, PartialEq)]
struct Active(bool);

/// Whether the profile picker should open automatically on launch.
pub fn should_show_on_launch(enabled: bool, account_count: usize) -> bool {
    enabled && account_count > 1
}

/// Returns a single uppercase avatar initial for a stored account.
pub fn profile_initial(username: &str, server_name: &str) -> String {
    let source = if !username.trim().is_empty() { username.trim() } else { server_name.trim() };
    source
        .chars()
        .next()
        .map(|ch| ch.to_uppercase().to_string())
        .unwrap_or_else(|| "?".to_owned())
}

/// Opens the profile picker if more than one saved account exists; otherwise dismisses cleanly.
pub fn open_profile_picker() {
    let open = session::accounts().len() > 1;
    global::<Active>().set(Active(open));
}

/// Dismisses the profile picker.
pub fn close_profile_picker() {
    global::<Active>().set(Active(false));
}

/// Whether the profile picker is active (tracked where read).
pub fn profile_picker_active() -> bool {
    global::<Active>().get().0
}

/// Full-screen D-pad-first "Who's watching?" profile picker.
pub fn profile_picker() -> AnyElement {
    let accounts = session::accounts();
    if accounts.len() <= 1 {
        set_timeout(std::time::Duration::from_millis(0), close_profile_picker);
        return view().flex_1().bg(theme().background).into_element();
    }

    // Back / Escape cancels and returns to the active session's shell when a session already exists.
    // On a cold-launch picker (no session yet), Back does not dismiss to an empty login screen.
    crate::back::on_back(|| {
        if profile_picker_active() && untracked(hooks::session).is_some() {
            close_profile_picker();
            true
        } else {
            false
        }
    });

    let active_stored = untracked(hooks::session).map(|server| server.to_stored());
    let loading = signal(false);
    let error = signal(None::<String>);
    let first_focus = element_ref();
    let tv = is_tv();
    let avatar_size = if tv { 104.0 } else { 84.0 };
    let card_width = if tv { 200.0 } else { 164.0 };

    if crate::ui::tokens::keys_now() {
        set_timeout(std::time::Duration::from_millis(120), move || first_focus.focus());
    }

    let initial_focus_idx = active_stored
        .as_ref()
        .and_then(|current| accounts.iter().position(|acc| acc.is_account_of(current)))
        .unwrap_or(0);

    scroll()
        .flex_1()
        .bg(theme().background)
        .on_key_down(|event: &KeyEvent| {
            if event.key.as_ref() == "Escape" && untracked(hooks::session).is_some() {
                close_profile_picker();
            }
        })
        .child(
            view()
                .flex_1()
                .w_full()
                .max_w(px(960.0))
                .self_center()
                .items_center()
                .justify_center()
                .px_8()
                .py(px(64.0))
                .gap_8()
                .child(
                    view()
                        .items_center()
                        .gap_2()
                        .child(
                            text("Who's watching?")
                                .text_3xl()
                                .font_weight(FontWeight::BOLD)
                                .text_color(theme().foreground),
                        )
                        .child(
                            text("Choose a profile to continue")
                                .text_base()
                                .text_color(theme().muted_foreground),
                        ),
                )
                .child(
                    view()
                        .flex_row()
                        .flex_wrap()
                        .justify_center()
                        .gap_6()
                        .children(accounts.into_iter().enumerate().map(move |(idx, stored)| {
                            let is_current = active_stored
                                .as_ref()
                                .is_some_and(|current| stored.is_account_of(current));
                            let display_name = if stored.username.trim().is_empty() {
                                "User".to_owned()
                            } else {
                                stored.username.clone()
                            };
                            let server_label = stored.name.clone();
                            let initial = profile_initial(&stored.username, &stored.name);
                            let label = if server_label.is_empty() {
                                display_name.clone()
                            } else {
                                format!("{display_name} · {server_label}")
                            };
                            let btn = button();
                            let btn = if idx == initial_focus_idx {
                                btn.element_ref(&first_focus)
                            } else {
                                btn
                            };
                            btn.w(px(card_width))
                                .p_5()
                                .rounded_2xl()
                                .items_center()
                                .gap_3()
                                .bg(ui::tokens::group())
                                .border_1()
                                .border_color(if is_current { theme().primary } else { theme().border })
                                .accessibility_label(label)
                                .transition_all()
                                .duration(motion::FAST)
                                .active(|s| s.scale(motion::PRESS_SCALE))
                                .focus_visible(|s| {
                                    s.scale(motion::FOCUS_SCALE)
                                        .outline(px(4.0))
                                        .outline_offset(px(3.0))
                                        .outline_color(theme().ring)
                                })
                                .opacity(move || if loading.get() { 0.6_f32 } else { 1.0_f32 })
                                .on_press(move || {
                                    if loading.get_untracked() {
                                        return;
                                    }
                                    if is_current {
                                        close_profile_picker();
                                        return;
                                    }
                                    error.set(None);
                                    loading.set(true);
                                    let target = stored.clone();
                                    spawn(async move {
                                        match hooks::switch_account(target).await {
                                            Ok(true) => {
                                                loading.set(false);
                                                close_profile_picker();
                                            }
                                            Ok(false) => {
                                                loading.set(false);
                                                error.set(Some("That account is signed out. Sign in again.".to_owned()));
                                            }
                                            Err(failure) => {
                                                loading.set(false);
                                                error.set(Some(failure.to_string()));
                                            }
                                        }
                                    });
                                })
                                .child(
                                    view()
                                        .relative()
                                        .child(
                                            avatar()
                                                .name(initial)
                                                .size(px(avatar_size))
                                                .fallback_style(move |s| {
                                                    s.rounded_full()
                                                        .items_center()
                                                        .justify_center()
                                                        .bg(avatar_color())
                                                        .text_color(theme().foreground)
                                                        .text_3xl()
                                                        .font_weight(FontWeight::BOLD)
                                                }),
                                        )
                                        .child(is_current.then(|| {
                                            view()
                                                .absolute()
                                                .right_0()
                                                .bottom_0()
                                                .size(px(28.0))
                                                .rounded_full()
                                                .items_center()
                                                .justify_center()
                                                .bg(theme().primary)
                                                .text_color(theme().primary_foreground)
                                                .child(icon(Phosphor::Check).size(px(16.0)))
                                        })),
                                )
                                .child(
                                    view()
                                        .items_center()
                                        .gap_1()
                                        .child(
                                            text(display_name)
                                                .text_lg()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .number_of_lines(1)
                                                .text_color(theme().foreground),
                                        )
                                        .child((!server_label.is_empty()).then(|| {
                                            text(server_label)
                                                .text_xs()
                                                .number_of_lines(1)
                                                .text_color(theme().muted_foreground)
                                        })),
                                )
                        })),
                )
                .child(when(
                    move || loading.get(),
                    || view().py_2().child(ui::spinner()),
                ))
                .child(when(
                    move || error.with(Option::is_some),
                    move || ui::menu_note(move || SharedString::from(error.get().unwrap_or_default())),
                ))
                .child(
                    view()
                        .pt_4()
                        .flex_row()
                        .gap_3()
                        .child(ui::text_button(
                            Variant::Secondary,
                            Size::Regular,
                            Phosphor::Plus,
                            "Add account",
                            || {
                                close_profile_picker();
                                hooks::sign_out();
                            },
                        )),
                ),
        )
        .into_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_picker_requires_setting_and_multiple_accounts() {
        assert!(!should_show_on_launch(false, 0));
        assert!(!should_show_on_launch(false, 3));
        assert!(!should_show_on_launch(true, 0));
        assert!(!should_show_on_launch(true, 1));
        assert!(should_show_on_launch(true, 2));
        assert!(should_show_on_launch(true, 5));
    }

    #[test]
    fn profile_initial_falls_back_gracefully() {
        assert_eq!(profile_initial("alice", "Home Server"), "A");
        assert_eq!(profile_initial("  bob", "Home"), "B");
        assert_eq!(profile_initial("", "Living Room"), "L");
        assert_eq!(profile_initial("   ", ""), "?");
    }
}
