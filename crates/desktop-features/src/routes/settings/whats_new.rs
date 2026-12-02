//! What's new (docs/library-control-plan.md, Phase 7; wireframe L11): the notes bundled for
//! each version, the sheet that shows them, and when it shows on its own.
//!
//! It shows once, over the first window that opens after an update to a version with notes,
//! and never on a first install ([`desktop_app::help::whats_new_at_launch`]); the version seen is
//! kept with the other preferences. A launch at login that stays in the menu bar opens no
//! window, so the notes wait for the next window. About's What's new row and Help › What's New
//! in Kitling show them at any time.

use desktop_app::help::{WhatsNewAtLaunch, whats_new_at_launch};
use desktop_app::preference_writer;
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use gpui::{App, FocusHandle, ObjectFit, Role, SharedString, Window, div, img, prelude::*, px};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, WindowExt as _, button::Button,
    button::ButtonVariants as _, h_flex, v_flex,
};

use super::help_presenters::{DONE, READ_ALL_CHANGES, release_notes_url, whats_new_title};

/// What one version changed, in at most five lines, each a thing a person can now do.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ReleaseNotes {
    pub(crate) version: &'static str,
    /// When it was released, as About and the sheet say it ("Nov 30").
    pub(crate) released: &'static str,
    pub(crate) lines: &'static [&'static str],
}

/// The most lines a version's notes have.
pub(crate) const MOST_LINES: usize = 5;

/// Every version's notes, newest first. A version without notes shows no sheet.
pub(crate) const NOTES: &[ReleaseNotes] = &[ReleaseNotes {
    version: "0.1.0",
    released: "Nov 30",
    lines: &[
        "Turn a resource off without deleting it.",
        "Tag several resources at once, and see what a tag costs each session.",
        "Version history shows what each update changed.",
        "Edits made in an AI harness’s own folder come back to your Library.",
        "Gemini CLI, GitHub Copilot, Cline, Kiro and Amp get your skills, and you can add your own.",
    ],
}];

/// This build's version.
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The notes for `version`, if it has any.
#[must_use]
pub(crate) fn notes_for(version: &str) -> Option<&'static ReleaseNotes> {
    NOTES.iter().find(|notes| notes.version == version)
}

/// The width of the sheet.
const SHEET_WIDTH: f32 = 480.;

/// Shows this version's notes once the window's root is in place, if this is the first window
/// since an update to it; otherwise only remembers the version as seen.
pub(crate) fn show_after_update(window: &Window, cx: &mut App) {
    window.defer(cx, |window, cx| {
        let seen = preference_writer::whats_new_seen(cx);
        let notes = notes_for(VERSION);
        match whats_new_at_launch(seen.as_deref(), VERSION, notes.is_some()) {
            WhatsNewAtLaunch::Show => {
                preference_writer::set_whats_new_seen(VERSION, cx);
                if let Some(notes) = notes {
                    open(notes, window, cx);
                }
            }
            WhatsNewAtLaunch::Record => preference_writer::set_whats_new_seen(VERSION, cx),
            WhatsNewAtLaunch::Nothing => {}
        }
    });
}

/// Opens this build's notes, when it has any (Help › What's New in Kitling, About's Show).
pub(crate) fn show_current(window: &mut Window, cx: &mut App) {
    if let Some(notes) = notes_for(VERSION) {
        open(notes, window, cx);
    }
}

/// Opens `notes` in the What's new sheet, with Done focused: the dialog would otherwise focus
/// its first tab stop, Read all changes, whose ring then competes with Done. Tab still reaches
/// it, Return closes, and Escape closes as before.
fn open(notes: &'static ReleaseNotes, window: &mut Window, cx: &mut App) {
    let title = SharedString::from(whats_new_title(notes.version));
    let done = cx.focus_handle();
    let initial_focus = std::cell::Cell::new(true);
    window.open_dialog(cx, move |dialog, window, cx| {
        // Only on the first build: a later rebuild must not take focus back from Tab.
        if initial_focus.replace(false) {
            done.focus(window, cx);
        }
        dialog
            .accessibility_label(title.clone())
            .w(px(SHEET_WIDTH))
            .px(px(28.))
            .py(px(28.))
            .close_button(false)
            .child(body(notes, &title, cx))
            .footer(footer(notes, &done))
    });
}

fn body(notes: &ReleaseNotes, title: &SharedString, cx: &App) -> impl IntoElement {
    v_flex()
        .id("whats-new")
        .gap_4()
        .child(
            h_flex()
                .gap_3()
                .items_center()
                .child(
                    div().size(px(44.)).flex_none().child(
                        img(crate::routes::setup::setup_view::SMALL_LOGO_PATH)
                            .size_full()
                            .object_fit(ObjectFit::Contain),
                    ),
                )
                .child(
                    v_flex()
                        .gap_0p5()
                        .child(
                            div()
                                .id("whats-new-title")
                                .test_support()
                                .role(Role::Heading)
                                .aria_level(1)
                                .aria_label(title.clone())
                                .text_base()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child(title.clone()),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(notes.released),
                        ),
                ),
        )
        .child(
            v_flex()
                .id("whats-new-lines")
                .test_support()
                .role(Role::List)
                .aria_label(title.clone())
                .gap_1p5()
                .children(
                    notes
                        .lines
                        .iter()
                        .take(MOST_LINES)
                        .enumerate()
                        .map(|(index, line)| {
                            h_flex()
                                .id(("whats-new-line", index))
                                .test_support()
                                .role(Role::ListItem)
                                .aria_label(*line)
                                .items_start()
                                .gap_2()
                                .text_sm()
                                .child(
                                    div()
                                        .flex_none()
                                        .text_color(cx.theme().muted_foreground)
                                        .child("•"),
                                )
                                .child(div().flex_1().min_w_0().child(*line))
                        }),
                ),
        )
}

fn footer(notes: &'static ReleaseNotes, done: &FocusHandle) -> impl IntoElement {
    let url = release_notes_url(notes.version);
    h_flex()
        .w_full()
        .items_center()
        .gap_2()
        .child(
            Button::new("whats-new-read-all")
                .link()
                .label(READ_ALL_CHANGES)
                .child(Icon::new(IconName::ExternalLink).xsmall())
                .accessibility_label(format!("{READ_ALL_CHANGES}, opens in your browser"))
                .tooltip(url.clone())
                .on_click(move |_, _, cx| {
                    if let Err(error) = (desktop_app::host::Host::get(cx).open_browser)(&url) {
                        tracing::warn!(%error, "the release notes couldn't be opened");
                    }
                }),
        )
        .child(div().flex_1())
        .child(
            app_button("whats-new-done", ButtonRole::Primary)
                .label(DONE)
                .track_focus(done)
                .on_click(|_, window, cx| window.close_dialog(cx)),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every version's notes are at most five lines, and this version has notes, so the first
    /// launch after updating to it shows them.
    #[test]
    fn notes_are_short_and_this_version_has_them() {
        for notes in NOTES {
            assert!(
                !notes.lines.is_empty() && notes.lines.len() <= MOST_LINES,
                "{}: {} lines",
                notes.version,
                notes.lines.len()
            );
        }
        assert!(notes_for(VERSION).is_some(), "no notes for {VERSION}");
        assert_eq!(notes_for("0.0.0-none"), None);
    }
}
