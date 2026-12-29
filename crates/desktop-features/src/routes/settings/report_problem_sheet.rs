//! The Report a problem sheet.
//!
//! A quiet pill naming what it was opened from (a crash or an error toast; none from Help), one
//! optional description, then everything that goes with it: the diagnostics, collapsed to one
//! row with Preview, and, when included, the last 200 log lines (read off the foreground
//! through [`desktop_app::host::Host::help`], home spelled `~` and tokens removed). Never a
//! Resource's name or contents. Open GitHub issue opens a new issue on `kitlinglabs/kitling` in
//! the browser; a report too long for a link goes to the clipboard first. Copy report is the
//! private way, and says Copied once it has.

use desktop_app::help::{
    LastProblem, ProblemSeverity, REPORT_LOG_LINES, UncleanExit, last_problem, readable_log_line,
    redact,
};
use desktop_app::host::Host;
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use desktop_ui::primitives::sheet_footer::sheet_footer;
use desktop_ui::primitives::status::{Tone, text_line, warning_line};
use desktop_ui::primitives::tab_focus::tab_moves_focus;
use engine::read_models::{HarnessVersionSummary, LibraryStatusReadModel};
use gpui::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Entity, Focusable as _, Role,
    SharedString, Task, Window, div, prelude::*, px,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _, Icon, IconName, Sizable as _,
    checkbox::Checkbox,
    h_flex,
    input::{InputEvent, Textarea, TextareaState},
    notification::Notification,
    v_flex,
};

use super::help_presenters::{
    BROWSER_UNAVAILABLE, CANCEL, COPIED_REPORT, COPY_REPORT, DELIVERY_ERROR, DESCRIPTION_LABEL,
    DESCRIPTION_PLACEHOLDER, DIAGNOSTICS_INCLUDED, Diagnostics, HIDE, HIDE_DIAGNOSTICS,
    HIDE_LOG_LINES, INCLUDE_LOG_LINES, LOG_LINES, NO_LOG_LINES, ON_CLIPBOARD, OPEN_GITHUB_ISSUE,
    PREVIEW, PREVIEW_DIAGNOSTICS, PUBLIC_NOTE, READING_LOG_LINES, REPORT_A_PROBLEM, SHOW,
    SHOW_LOG_LINES, UNEXPECTED_QUIT, arch_label, diagnostics_lines, diagnostics_summary,
    issue_link, report_text,
};
use super::whats_new::VERSION;

const SHEET_WIDTH: f32 = 560.;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ReportTrigger {
    UnexpectedQuit(UncleanExit),
    DeliveryError,
}

impl ReportTrigger {
    #[must_use]
    pub(crate) const fn label(&self) -> &'static str {
        match self {
            Self::UnexpectedQuit(_) => UNEXPECTED_QUIT,
            Self::DeliveryError => DELIVERY_ERROR,
        }
    }

    fn session(&self) -> Option<String> {
        match self {
            Self::UnexpectedQuit(exit) => Some(exit.session_id.clone()),
            Self::DeliveryError => None,
        }
    }
    fn panic(&self) -> Option<String> {
        match self {
            Self::UnexpectedQuit(exit) => exit.panic.clone(),
            Self::DeliveryError => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Expanded {
    diagnostics: bool,
    logs: bool,
}

struct LogRead {
    lines: Vec<String>,
    last_problem: Option<LastProblem>,
    macos: Option<String>,
}

pub(crate) struct ReportProblemSheet {
    description: Entity<TextareaState>,
    trigger: Option<ReportTrigger>,
    diagnostics: Diagnostics,
    log_lines: Option<Vec<String>>,
    include_logs: bool,
    shown: Expanded,
    copied: bool,
    browser_unavailable: bool,
    sheet_handle: Option<crate::shell::native_sheet::NativeSheetHandle>,
    _read: Task<()>,
    _description_changed: gpui::Subscription,
}

impl ReportProblemSheet {
    pub(crate) fn new(
        status: Option<&LibraryStatusReadModel>,
        trigger: Option<ReportTrigger>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let description = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(4)
                .placeholder(DESCRIPTION_PLACEHOLDER)
        });
        let help = Host::get(cx).help;
        let session = trigger.as_ref().and_then(ReportTrigger::session);
        let recorded_panic = trigger.as_ref().and_then(ReportTrigger::panic);
        let read = cx.background_spawn(async move {
            let raw = help.log_lines(session.as_deref(), REPORT_LOG_LINES);
            let home = help.home();
            let last_problem = recorded_panic
                .map(|panic| LastProblem {
                    severity: ProblemSeverity::Error,
                    message: redact(&panic, home.as_deref()),
                })
                .or_else(|| {
                    last_problem(&raw).map(|problem| LastProblem {
                        severity: problem.severity,
                        message: redact(&problem.message, home.as_deref()),
                    })
                });
            LogRead {
                last_problem,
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
                sheet.diagnostics.last_problem = read.last_problem;
                sheet.diagnostics.macos = read.macos;
                sheet.log_lines = Some(read.lines);
                cx.notify();
            });
        });
        let description_changed = cx.subscribe(&description, |sheet, _, event, cx| {
            if matches!(event, InputEvent::Change) && sheet.copied {
                sheet.copied = false;
                cx.notify();
            }
        });
        Self {
            description,
            trigger,
            diagnostics: diagnostics(status, cx),
            log_lines: None,
            include_logs: true,
            shown: Expanded::default(),
            copied: false,
            browser_unavailable: false,
            sheet_handle: None,
            _read: read,
            _description_changed: description_changed,
        }
    }

    pub(crate) fn diagnostics_lines(&self) -> Vec<String> {
        diagnostics_lines(&self.diagnostics)
    }

    fn description_text(&self, cx: &App) -> String {
        self.description.read(cx).value().to_string()
    }

    pub(crate) fn report(&self, cx: &App) -> String {
        let log_lines = self.log_lines.as_deref().filter(|_| self.include_logs);
        report_text(
            &self.description_text(cx),
            &self.diagnostics_lines(),
            log_lines,
        )
    }

    pub(crate) fn diagnostics_summary(&self) -> String {
        let log_lines = self
            .include_logs
            .then(|| self.log_lines.as_ref().map_or(REPORT_LOG_LINES, Vec::len));
        diagnostics_summary(&self.diagnostics, log_lines)
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(self.report(cx)));
        self.copied = true;
        cx.notify();
    }

    /// Opens the issue and closes the sheet. When the browser can't open, the sheet stays, with
    /// the report and its Copy button.
    fn open_issue(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let link = issue_link(
            &domain::issue::title(&self.description_text(cx)),
            &self.report(cx),
        );
        if let Some(text) = &link.clipboard {
            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
        }
        if let Err(error) = (Host::get(cx).open_browser)(&link.url) {
            tracing::warn!(%error, "the new issue couldn't be opened");
            self.browser_unavailable = true;
            cx.notify();
            return;
        }
        if let Some(handle) = &self.sheet_handle {
            handle.close(cx);
        } else if window.sheet_parent().is_some() {
            window.remove_window();
        }
        if link.clipboard.is_some() {
            crate::shell::native_sheet::push_host_notification(
                window,
                Notification::info(ON_CLIPBOARD),
                cx,
            );
        }
    }

    pub(crate) fn footer(sheet: &Entity<Self>, cx: &App) -> AnyElement {
        let copied = sheet.read(cx).copied;
        let copy = sheet.clone();
        let open = sheet.clone();
        sheet_footer()
            .child(
                app_button("report-copy", ButtonRole::Neutral)
                    .label(if copied { COPIED_REPORT } else { COPY_REPORT })
                    .when(copied, |button| button.icon(IconName::Check))
                    .on_click(move |_, _, cx| {
                        copy.update(cx, Self::copy);
                    }),
            )
            .child(div().flex_1())
            .child(
                app_button("report-cancel", ButtonRole::Neutral)
                    .label(CANCEL)
                    .on_click(|_, window, _| window.remove_window()),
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

    fn mono_block(id: &'static str, label: &'static str, lines: &[String], cx: &App) -> AnyElement {
        Self::mono_panel(cx)
            .child(Self::mono_lines(id, label, lines, cx))
            .into_any_element()
    }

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
            .children(
                lines
                    .iter()
                    .enumerate()
                    .map(|(index, line)| text_line((id, index), line.clone()).min_w_0()),
            )
            .into_any_element()
    }

    /// "Diagnostics included: Kitling 0.2.0, macOS 26.1, …" with Preview (or Hide).
    fn diagnostics_row(&self, cx: &Context<Self>) -> AnyElement {
        let summary = self.diagnostics_summary();
        let shown = self.shown.diagnostics;
        h_flex()
            .w_full()
            .items_center()
            .gap_2()
            .child(
                h_flex()
                    .id("report-diagnostics-summary")
                    .test_support()
                    .role(Role::Label)
                    .aria_label(SharedString::from(format!(
                        "{DIAGNOSTICS_INCLUDED}: {summary}"
                    )))
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(
                        div()
                            .flex_none()
                            .text_color(cx.theme().foreground)
                            .child(format!("{DIAGNOSTICS_INCLUDED}:")),
                    )
                    .child(div().min_w_0().truncate().child(summary)),
            )
            .child(
                app_button("report-show-diagnostics", ButtonRole::Neutral)
                    .xsmall()
                    .label(if shown { HIDE } else { PREVIEW })
                    .accessibility_label(if shown {
                        HIDE_DIAGNOSTICS
                    } else {
                        PREVIEW_DIAGNOSTICS
                    })
                    .on_click(cx.listener(|sheet, _, _, cx| {
                        sheet.shown.diagnostics = !sheet.shown.diagnostics;
                        cx.notify();
                    })),
            )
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

fn trigger_pill(trigger: &ReportTrigger, cx: &App) -> AnyElement {
    let label = trigger.label();
    h_flex()
        .id("report-trigger")
        .test_support()
        .role(Role::Label)
        .aria_label(label)
        .self_start()
        .items_center()
        .gap_1()
        .px_2()
        .py_0p5()
        .rounded_full()
        .bg(cx.theme().muted)
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(
            Icon::new(IconName::TriangleAlert)
                .xsmall()
                .text_color(cx.theme().warning),
        )
        .child(label)
        .into_any_element()
}

fn diagnostics(status: Option<&LibraryStatusReadModel>, cx: &App) -> Diagnostics {
    let active = cx
        .try_global::<desktop_app::supervisor::ApplicationSupervisor>()
        .map_or_default(|supervisor| supervisor.active_harnesses(cx));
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
        last_problem: None,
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
            .map(tab_moves_focus)
            .on_action(|_: &gpui_component::input::Escape, window, cx| {
                window.dispatch_action(Box::new(gpui_component::dialog::Cancel), cx);
            })
            .gap_4()
            // Room for the field's focus ring, which the dialog body would clip.
            .py_1()
            .when(self.browser_unavailable, |this| {
                this.child(warning_line(
                    "report-browser-unavailable",
                    BROWSER_UNAVAILABLE,
                    Tone::Warning,
                    cx,
                ))
            })
            .children(
                self.trigger
                    .as_ref()
                    .map(|trigger| trigger_pill(trigger, cx)),
            )
            .child(
                Textarea::new(&self.description)
                    .aria_label(DESCRIPTION_LABEL)
                    .min_h(px(88.)),
            )
            .child(
                v_flex()
                    .gap_2()
                    .child(self.diagnostics_row(cx))
                    .when(self.shown.diagnostics, |this| {
                        this.child(Self::mono_block(
                            "report-diagnostics",
                            DIAGNOSTICS_INCLUDED,
                            &self.diagnostics_lines(),
                            cx,
                        ))
                    })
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
                                            sheet.copied = false;
                                            cx.notify();
                                        });
                                    }),
                            )
                            .child(
                                app_button("report-show-logs", ButtonRole::Neutral)
                                    .xsmall()
                                    .label(if self.shown.logs { HIDE } else { SHOW })
                                    .accessibility_label(if self.shown.logs {
                                        HIDE_LOG_LINES
                                    } else {
                                        SHOW_LOG_LINES
                                    })
                                    .on_click(move |_, _, cx| {
                                        toggle.update(cx, |sheet, cx| {
                                            sheet.shown.logs = !sheet.shown.logs;
                                            cx.notify();
                                        });
                                    }),
                            ),
                    )
                    .when(self.shown.logs, |this| this.child(self.log_block(cx)))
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

/// Opens the Report a problem sheet over `window`, its description made in the sheet's own window
/// so it has the caret there. `None`, logged, when the sheet cannot open.
pub(crate) fn open(
    status: Option<&LibraryStatusReadModel>,
    trigger: Option<ReportTrigger>,
    window: &Window,
    cx: &mut App,
) -> Option<Entity<ReportProblemSheet>> {
    let spec = crate::shell::native_sheet::NativeSheetSpec::without_body(
        |_| REPORT_A_PROBLEM.into(),
        gpui::size(px(SHEET_WIDTH), px(460.)),
    )
    .id("report-problem-sheet-window")
    .min_size(gpui::size(px(440.), px(360.)))
    .resizable(true)
    .scrollable_body(true);
    let opened = crate::shell::native_sheet::open_native_sheet_with(
        window,
        cx,
        spec,
        |spec, sheet_window, cx| {
            let sheet = cx.new(|cx| ReportProblemSheet::new(status, trigger, sheet_window, cx));
            let focus = sheet.read(cx).description.focus_handle(cx);
            let footer_body = sheet.clone();
            let spec = spec
                .body_view(sheet.clone())
                .initial_focus(move |_, _| Some(focus.clone()))
                .footer(move |_, cx| ReportProblemSheet::footer(&footer_body, cx));
            (spec, sheet)
        },
    );
    match opened {
        Ok((handle, sheet)) => {
            sheet.update(cx, |sheet, _| sheet.sheet_handle = Some(handle));
            Some(sheet)
        }
        Err(error) => {
            tracing::warn!(%error, "the Report a problem sheet could not open");
            None
        }
    }
}

#[cfg(test)]
#[path = "report_problem_sheet_tests.rs"]
mod tests;
