//! The Report a problem sheet (docs/library-control-plan.md, Phase 7; wireframe L10).
//!
//! One optional description, then everything that goes with it, on screen: the diagnostics
//! block and, when included, the last 200 log lines (read off the foreground through
//! [`desktop_app::host::Host::help`], home spelled `~` and tokens removed). Never a Resource's
//! name or contents. Open GitHub issue opens a new issue on `kitling/releases` in the browser;
//! a report too long for a link goes to the clipboard first. Copy is the private way.

use desktop_app::help::{REPORT_LOG_LINES, UncleanExit, last_problem, readable_log_line, redact};
use desktop_app::host::Host;
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use engine::read_models::{HarnessVersionSummary, LibraryStatusReadModel};
use gpui::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Entity, Role, SharedString, Task,
    Window, div, prelude::*, px,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, WindowExt as _,
    checkbox::Checkbox,
    h_flex,
    input::{Textarea, TextareaState},
    notification::Notification,
    v_flex,
};

use super::help_presenters::{
    BROWSER_UNAVAILABLE, CANCEL, COPIED, COPY, DESCRIPTION_LABEL, DESCRIPTION_PLACEHOLDER,
    Diagnostics, HIDE, HIDE_LOG_LINES, INCLUDE_LOG_LINES, LOG_LINES, NO_LOG_LINES, ON_CLIPBOARD,
    OPEN_GITHUB_ISSUE, PUBLIC_NOTE, READING_LOG_LINES, REPORT_A_PROBLEM, SENT_WITH_IT, SHOW,
    SHOW_LOG_LINES, arch_label, diagnostics_lines, issue_link, issue_title, report_text,
};
use super::whats_new::VERSION;

/// The sheet's width.
const SHEET_WIDTH: f32 = 560.;

/// What the logs gave the report, read off the foreground.
struct LogRead {
    /// Readable and redacted.
    lines: Vec<String>,
    last_error: Option<String>,
    macos: Option<String>,
}

/// The sheet's description, what goes with it, and the log lines' state.
pub(crate) struct ReportProblemSheet {
    description: Entity<TextareaState>,
    diagnostics: Diagnostics,
    /// `None` while the logs are read.
    log_lines: Option<Vec<String>>,
    include_logs: bool,
    logs_shown: bool,
    _read: Task<()>,
}

impl ReportProblemSheet {
    /// The sheet for this Library's `status`; `crash` reports that session, with its log lines.
    pub(crate) fn new(
        status: Option<&LibraryStatusReadModel>,
        crash: Option<UncleanExit>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let description = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(4)
                .placeholder(DESCRIPTION_PLACEHOLDER)
        });
        description.update(cx, |description, cx| description.focus(window, cx));
        let help = Host::get(cx).help;
        let session = crash.map(|crash| crash.session_id);
        let read = cx.background_spawn(async move {
            let raw = help.log_lines(session.as_deref(), REPORT_LOG_LINES);
            let home = help.home();
            LogRead {
                last_error: last_problem(&raw).map(|problem| redact(&problem, home.as_deref())),
                lines: raw
                    .iter()
                    .map(|line| redact(&readable_log_line(line), home.as_deref()))
                    .collect(),
                macos: help.system_version(),
            }
        });
        let read = cx.spawn(async move |sheet, cx| {
            let read = read.await;
            let _ = sheet.update(cx, |sheet, cx| {
                sheet.diagnostics.last_error = read.last_error;
                sheet.diagnostics.macos = read.macos;
                sheet.log_lines = Some(read.lines);
                cx.notify();
            });
        });
        Self {
            description,
            diagnostics: diagnostics(status, cx),
            log_lines: None,
            include_logs: true,
            logs_shown: false,
            _read: read,
        }
    }

    /// The diagnostics block, as shown and sent.
    pub(crate) fn diagnostics_lines(&self) -> Vec<String> {
        diagnostics_lines(&self.diagnostics)
    }

    fn description_text(&self, cx: &App) -> String {
        self.description.read(cx).value().to_string()
    }

    /// The report as it is sent: the description, the diagnostics and, when included, the
    /// log lines.
    pub(crate) fn report(&self, cx: &App) -> String {
        let log_lines = self.log_lines.as_deref().filter(|_| self.include_logs);
        report_text(
            &self.description_text(cx),
            &self.diagnostics_lines(),
            log_lines,
        )
    }

    /// Copy: the report to the clipboard, to send privately.
    fn copy(&self, window: &mut Window, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(self.report(cx)));
        window.push_notification(Notification::success(COPIED), cx);
    }

    /// Open GitHub issue: the prefilled new-issue page, the report first on the clipboard when
    /// it is too long for the link.
    fn open_issue(&self, window: &mut Window, cx: &mut Context<Self>) {
        let link = issue_link(&issue_title(&self.description_text(cx)), &self.report(cx));
        if let Some(text) = &link.clipboard {
            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
        }
        let opened = (Host::get(cx).open_browser)(&link.url);
        window.close_dialog(cx);
        match opened {
            Err(error) => {
                tracing::warn!(%error, "the new issue couldn't be opened");
                window.push_notification(Notification::warning(BROWSER_UNAVAILABLE), cx);
            }
            Ok(()) if link.clipboard.is_some() => {
                window.push_notification(Notification::info(ON_CLIPBOARD), cx);
            }
            Ok(()) => {}
        }
    }

    /// The footer: Copy, then Cancel and Open GitHub issue.
    pub(crate) fn footer(sheet: &Entity<Self>) -> AnyElement {
        let copy = sheet.clone();
        let open = sheet.clone();
        h_flex()
            .w_full()
            .items_center()
            .gap_2()
            .child(
                app_button("report-copy", ButtonRole::Neutral)
                    .label(COPY)
                    .on_click(move |_, window, cx| {
                        copy.update(cx, |sheet, cx| sheet.copy(window, cx));
                    }),
            )
            .child(div().flex_1())
            .child(
                app_button("report-cancel", ButtonRole::Neutral)
                    .label(CANCEL)
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            )
            .child(
                app_button("report-open-issue", ButtonRole::Primary)
                    .label(OPEN_GITHUB_ISSUE)
                    .on_click(move |_, window, cx| {
                        open.update(cx, |sheet, cx| sheet.open_issue(window, cx));
                    }),
            )
            .into_any_element()
    }

    /// `lines` in the mono font on the muted panel, as one group named `label`.
    fn mono_block(id: &'static str, label: &'static str, lines: &[String], cx: &App) -> AnyElement {
        Self::mono_panel(cx)
            .child(Self::mono_lines(id, label, lines, cx))
            .into_any_element()
    }

    /// The muted panel a mono block sits on.
    fn mono_panel(cx: &App) -> gpui::Div {
        div()
            .w_full()
            .p_2()
            .rounded(cx.theme().radius)
            .bg(cx.theme().muted)
    }

    fn mono_lines(id: &'static str, label: &'static str, lines: &[String], cx: &App) -> AnyElement {
        v_flex()
            .id(id)
            .test_support()
            .role(Role::Group)
            .aria_label(label)
            .w_full()
            .gap_0p5()
            .text_xs()
            .font_family(cx.theme().mono_font_family.clone())
            .children(lines.iter().enumerate().map(|(index, line)| {
                div()
                    .id((id, index))
                    .test_support()
                    .role(Role::Label)
                    .aria_label(SharedString::from(line.clone()))
                    .min_w_0()
                    .child(line.clone())
            }))
            .into_any_element()
    }

    /// The log lines, scrolling inside the panel's padding so a cut line never meets its edge.
    fn log_block(&self, cx: &App) -> AnyElement {
        let lines = match &self.log_lines {
            None => vec![READING_LOG_LINES.to_owned()],
            Some(lines) if lines.is_empty() => vec![NO_LOG_LINES.to_owned()],
            Some(lines) => lines.clone(),
        };
        Self::mono_panel(cx)
            .child(
                div()
                    .id("report-log-lines-scroll")
                    .max_h(px(164.))
                    .overflow_y_scroll()
                    .child(Self::mono_lines("report-log-lines", LOG_LINES, &lines, cx)),
            )
            .into_any_element()
    }
}

/// What a report says about this Mac and Library before the logs are read: versions, counts
/// and the harnesses that get the Library (with the version a probe observed, when one did).
fn diagnostics(status: Option<&LibraryStatusReadModel>, cx: &App) -> Diagnostics {
    let active = cx
        .try_global::<desktop_app::supervisor::ApplicationSupervisor>()
        .map(|supervisor| supervisor.active_harnesses(cx))
        .unwrap_or_default();
    let harnesses = active
        .iter()
        .map(|harness| {
            let version = status
                .and_then(|status| {
                    status
                        .harnesses
                        .iter()
                        .find(|observed| observed.harness == *harness)
                })
                .and_then(|observed| match &observed.runtime_version {
                    HarnessVersionSummary::Observed(version) => Some(version.clone()),
                    _ => None,
                });
            (
                runtime::harness_catalog::display_name(*harness).to_owned(),
                version,
            )
        })
        .collect();
    Diagnostics {
        version: VERSION.to_owned(),
        arch: arch_label(std::env::consts::ARCH),
        macos: None,
        schema: runtime::library::LIBRARY_SCHEMA_VERSION,
        counts: status.map(|status| (status.resource_count, status.projects.len())),
        harnesses,
        last_error: None,
    }
}

impl gpui::Render for ReportProblemSheet {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let include = cx.entity();
        let toggle = cx.entity();
        v_flex()
            .id("report-problem-sheet")
            .role(Role::Group)
            .aria_label(REPORT_A_PROBLEM)
            .gap_4()
            // Room for the field's focus ring, which the dialog body would clip.
            .py_1()
            .child(
                Textarea::new(&self.description)
                    .aria_label(DESCRIPTION_LABEL)
                    .min_h(px(88.)),
            )
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(SENT_WITH_IT),
                    )
                    .child(Self::mono_block(
                        "report-diagnostics",
                        SENT_WITH_IT,
                        &self.diagnostics_lines(),
                        cx,
                    ))
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Checkbox::new("report-include-logs")
                                    .label(INCLUDE_LOG_LINES)
                                    .checked(self.include_logs)
                                    .on_click(move |checked, _, cx| {
                                        let checked = *checked;
                                        include.update(cx, |sheet, cx| {
                                            sheet.include_logs = checked;
                                            cx.notify();
                                        });
                                    }),
                            )
                            .child(
                                app_button("report-show-logs", ButtonRole::Neutral)
                                    .xsmall()
                                    .label(if self.logs_shown { HIDE } else { SHOW })
                                    .accessibility_label(if self.logs_shown {
                                        HIDE_LOG_LINES
                                    } else {
                                        SHOW_LOG_LINES
                                    })
                                    .on_click(move |_, _, cx| {
                                        toggle.update(cx, |sheet, cx| {
                                            sheet.logs_shown = !sheet.logs_shown;
                                            cx.notify();
                                        });
                                    }),
                            ),
                    )
                    .when(self.logs_shown, |this| this.child(self.log_block(cx)))
                    .child(
                        h_flex()
                            .id("report-public-note")
                            .test_support()
                            .role(Role::Note)
                            .aria_label(PUBLIC_NOTE)
                            .items_center()
                            .gap_1p5()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(Icon::new(IconName::Info).xsmall())
                            .child(PUBLIC_NOTE),
                    ),
            )
    }
}

/// Opens the sheet over `window` for the Library whose status is `status`; `crash` reports
/// the session that didn't quit cleanly, with that session's log lines.
pub(crate) fn open(
    status: Option<&LibraryStatusReadModel>,
    crash: Option<UncleanExit>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ReportProblemSheet> {
    let sheet = cx.new(|cx| ReportProblemSheet::new(status, crash, window, cx));
    let body = sheet.clone();
    window.open_dialog(cx, move |dialog, _, _| {
        dialog
            .title(REPORT_A_PROBLEM)
            .accessibility_label(REPORT_A_PROBLEM)
            .w(px(SHEET_WIDTH))
            .px(px(28.))
            .py(px(28.))
            .close_button(false)
            .overlay_closable(false)
            .child(body.clone())
            .footer(ReportProblemSheet::footer(&body))
    });
    sheet
}

#[cfg(test)]
#[path = "report_problem_sheet_tests.rs"]
mod tests;
