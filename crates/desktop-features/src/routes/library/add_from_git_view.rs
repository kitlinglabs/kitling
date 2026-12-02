//! The Add from Git sheet's body (design spec S3; S6a for a proposed source). It observes
//! [`AddFromGitSheet`] and renders the URL field and "Branch and folder" (or, for a proposed
//! source, what was proposed, read-only, with who asked and "⚑ New host"), the error under the
//! field with its one recovery, and the footer. Continue only fetches, so a bare Return may press
//! it; what it fetched then installs in one click, granting nothing. Escape cancels, a fetch
//! included.

use super::add_from_git::{
    ADD_TITLE, AddFromGitSheet, BRANCH_AND_FOLDER, BRANCH_LABEL, CANCEL, CONTINUE, DECLINE,
    ErrorField, FOLDER_LABEL, FieldFocus, GETTING_FILES, NEW_HOST, REVIEW_FILES, Recovery,
    URL_HINT, URL_LABEL,
};
use super::library_session_controller::LibrarySessionController;
use crate::presenters::actor_display;
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use desktop_ui::primitives::status::announce;
use desktop_ui::primitives::status::muted_line;
use desktop_ui::primitives::status::{Tone, badge};
use domain::trust::visible_text;
use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, FocusHandle, Focusable, Render, Role,
    SharedString, Subscription, WeakEntity, Window, div, prelude::*, px,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, IconName,
    collapsible::Collapsible,
    form, h_flex,
    input::{Input, InputEvent, InputState},
    progress::Progress,
    v_flex,
};

/// The sheet body and its three fields.
pub(crate) struct AddFromGitView {
    sheet: Entity<AddFromGitSheet>,
    controller: WeakEntity<LibrarySessionController>,
    url: Entity<InputState>,
    reference: Entity<InputState>,
    path: Entity<InputState>,
    focus: FocusHandle,
    /// The error's recovery button, focused when the fix is not in a field.
    recovery: FocusHandle,
    _observe: Subscription,
    /// Redraws as the URL changes, so a Discover result's flags show only while it is named.
    _url_changed: Subscription,
}

/// A click handler that runs `choice` on the session controller.
pub(crate) fn on_controller(
    controller: &WeakEntity<LibrarySessionController>,
    choice: fn(&mut LibrarySessionController, &mut Window, &mut Context<LibrarySessionController>),
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    let controller = controller.clone();
    move |_, window, cx| {
        let _ = controller.update(cx, |controller, cx| choice(controller, window, cx));
    }
}

impl AddFromGitView {
    pub(crate) fn new(
        sheet: Entity<AddFromGitSheet>,
        controller: WeakEntity<LibrarySessionController>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = |placeholder: &'static str, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let url = input("https://github.com/owner/repository", window, cx);
        let reference = input("Default branch", window, cx);
        let path = input("Whole repository, or a skill folder", window, cx);
        let observe = cx.observe(&sheet, |_, _, cx| cx.notify());
        let url_changed =
            cx.subscribe_in(&url, window, |this, url, event: &InputEvent, window, cx| {
                if !matches!(event, InputEvent::Change) {
                    return;
                }
                // A pasted GitHub folder link fills all three fields.
                let typed = url.read(cx).value().to_string();
                if let Some(split) = super::add_from_git::split_github_link(&typed) {
                    for (input, value) in [
                        (url, split.url),
                        (&this.reference, split.reference),
                        (&this.path, split.path),
                    ] {
                        input.update(cx, |input, cx| input.set_value(&value, window, cx));
                    }
                    this.sheet
                        .update(cx, super::add_from_git::AddFromGitSheet::split_link_pasted);
                }
                cx.notify();
            });
        Self {
            sheet,
            controller,
            url,
            reference,
            path,
            focus: cx.focus_handle(),
            recovery: cx.focus_handle(),
            _observe: observe,
            _url_changed: url_changed,
        }
    }

    /// Fills the URL field (Install on a Discover result).
    pub(crate) fn set_url(&self, url: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.url
            .update(cx, |field, cx| field.set_value(url.to_owned(), window, cx));
    }

    /// Continue: what the fields hold now.
    pub(crate) fn fields(&self, cx: &App) -> (String, String, String) {
        (
            self.url.read(cx).value().to_string(),
            self.reference.read(cx).value().to_string(),
            self.path.read(cx).value().to_string(),
        )
    }

    fn mono(text: String, cx: &App) -> AnyElement {
        div()
            .font_family(cx.theme().mono_font_family.clone())
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(text)
            .into_any_element()
    }

    /// The editable fields (S3), each error under the field that caused it.
    fn fields_content(&self, busy: bool, cx: &Context<Self>) -> Vec<AnyElement> {
        let sheet = self.sheet.read(cx);
        let error = sheet.error().cloned();
        let error_for = |field: ErrorField| {
            error
                .as_ref()
                .filter(|error| error.field == field)
                .map(|error| SharedString::from(error.message.clone()))
        };
        let toggle = self.sheet.clone();
        let url_error = error_for(ErrorField::Url);
        let url_field = form::field()
            .id("add-from-git-url")
            .label(URL_LABEL)
            .map(|field| match url_error {
                None => field.description(URL_HINT),
                // The refusal names every form, so it stands in for the hint, wrapped to the
                // field's width (the field's own error line keeps to one line).
                Some(error) => field
                    .accessibility_description(error.clone())
                    .description_fn(move |_, cx| {
                        h_flex()
                            .id("add-from-git-url-error")
                            .test_support()
                            .role(Role::Alert)
                            .aria_label(error.clone())
                            .items_start()
                            .gap_1()
                            .text_color(cx.theme().danger)
                            .child(Icon::new(IconName::CircleX).flex_shrink_0().mt(px(2.)))
                            .child(div().flex_1().min_w_0().child(error.clone()))
                    }),
            })
            .w_full()
            .child(Input::new(&self.url).aria_label(URL_LABEL).disabled(busy));
        // GitHub's short form, resolved as it is typed.
        let typed = self.url.read(cx).value();
        let short_form = super::add_from_git::short_form(&typed).map(|short| {
            muted_line("add-from-git-short-form", short.line(), cx).into_any_element()
        });
        let branch = Collapsible::new()
            .open(sheet.branch_open())
            .gap(px(8.))
            .child(
                app_button("add-from-git-branch", ButtonRole::Neutral)
                    .label(BRANCH_AND_FOLDER)
                    .aria_expanded(sheet.branch_open())
                    .on_click(move |_, _, cx| {
                        toggle.update(cx, AddFromGitSheet::toggle_branch);
                    }),
            )
            .content(
                v_flex()
                    .gap(px(12.))
                    .child(
                        form::field()
                            .id("add-from-git-reference")
                            .label(BRANCH_LABEL)
                            .when_some(error_for(ErrorField::Branch), form::Field::error)
                            .w_full()
                            .child(
                                Input::new(&self.reference)
                                    .aria_label(BRANCH_LABEL)
                                    .disabled(busy),
                            ),
                    )
                    .child(
                        form::field()
                            .id("add-from-git-path")
                            .label(FOLDER_LABEL)
                            .when_some(error_for(ErrorField::Folder), form::Field::error)
                            .w_full()
                            .child(
                                Input::new(&self.path)
                                    .aria_label(FOLDER_LABEL)
                                    .disabled(busy),
                            ),
                    ),
            );
        // A Discover result's repository keeps its result's flags while the URL names it.
        let flags = sheet
            .discovered_at(&typed)
            .map(|discovered| {
                crate::routes::discover::discover_view::flag_pills(
                    "add-from-git-url",
                    &discovered.flags,
                )
            })
            .filter(|pills| !pills.is_empty())
            .map(|pills| h_flex().gap(px(8.)).children(pills).into_any_element());
        let mut content = vec![url_field.into_any_element()];
        content.extend(short_form);
        content.extend(flags);
        content.push(branch.into_any_element());
        content
    }

    /// While a large fetch runs: an indeterminate bar and the bytes so far (Cancel stops it).
    fn progress(received: &str, cx: &App) -> AnyElement {
        let label = format!("{GETTING_FILES} · {received}");
        v_flex()
            .id("add-from-git-progress")
            .role(Role::Status)
            .aria_label(label.clone())
            // Announced once by its steady words, not on every byte count.
            .child(announce("add-from-git-progress", GETTING_FILES))
            .gap(px(6.))
            .child(
                Progress::new("add-from-git-progress-bar")
                    .loading(true)
                    .accessibility_label(label.clone()),
            )
            .child(muted_line("add-from-git-progress-text", label, cx))
            .into_any_element()
    }

    /// What an agent or the command line proposed, read-only (S6a).
    fn request_content(&self, cx: &Context<Self>) -> Vec<AnyElement> {
        let Some(request) = self.sheet.read(cx).request().cloned() else {
            return Vec::new();
        };
        let mut lines = vec![
            h_flex()
                .gap(px(8.))
                .items_center()
                .child(muted_line(
                    "add-from-git-asked-by",
                    format!("Asked by {}", actor_display(&request.request.actor)),
                    cx,
                ))
                .when(request.new_host, |this| {
                    this.child(badge("add-from-git-new-host", NEW_HOST, Tone::Warning))
                })
                .into_any_element(),
            Self::mono(visible_text(request.source.url.as_str()), cx),
        ];
        if let Some(reference) = &request.source.reference {
            lines.push(Self::mono(
                format!("{BRANCH_LABEL}: {}", visible_text(reference.as_str())),
                cx,
            ));
        }
        if let Some(path) = &request.source.path {
            lines.push(Self::mono(
                format!("{FOLDER_LABEL}: {}", visible_text(path.as_str())),
                cx,
            ));
        }
        if let Some(error) = self.sheet.read(cx).error() {
            lines.push(
                muted_line("add-from-git-request-error", error.message.clone(), cx)
                    .role(Role::Alert)
                    .into_any_element(),
            );
        }
        lines
    }
}

impl AddFromGitView {
    /// Puts pending values in the fields and moves focus where the sheet asked, once each.
    fn apply_pending(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(prefill) = self.sheet.update(cx, |sheet, _| sheet.take_prefill()) {
            for (input, value) in [
                (&self.url, prefill.url),
                (&self.reference, prefill.reference),
                (&self.path, prefill.path),
            ] {
                input.update(cx, |input, cx| input.set_value(&value, window, cx));
            }
        }
        if let Some(field) = self.sheet.update(cx, |sheet, _| sheet.take_focus()) {
            let target = match field {
                FieldFocus::Url => Some(&self.url),
                FieldFocus::Branch => Some(&self.reference),
                FieldFocus::Folder => Some(&self.path),
                FieldFocus::Recovery => None,
            };
            match target {
                Some(input) => input.read(cx).focus_handle(cx).focus(window, cx),
                None => self.recovery.focus(window, cx),
            }
        }
    }
}

impl AddFromGitView {
    /// The error's one recovery: Retry fetches again, Install tools asks macOS for git, Choose
    /// Library runs the File menu's action, and the rest put the cursor where the fix goes.
    fn recovery_button(&self, recovery: Recovery) -> impl IntoElement {
        let sheet = self.sheet.clone();
        let controller = self.controller.clone();
        app_button("add-from-git-recover", ButtonRole::Neutral)
            .label(recovery.label())
            .track_focus(&self.recovery)
            .on_click(move |_, window, cx| {
                sheet.update(cx, |sheet, cx| sheet.recover(recovery, cx));
                let _ = controller.update(cx, |controller, cx| match recovery {
                    Recovery::Retry => controller.continue_add_from_git(window, cx),
                    Recovery::InstallTools => {
                        LibrarySessionController::install_command_line_tools(cx);
                    }
                    Recovery::ChangeUrl | Recovery::ChooseFolder | Recovery::ChooseBranch => {}
                });
            })
    }
}

impl Focusable for AddFromGitView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for AddFromGitView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.apply_pending(window, cx);
        let sheet = self.sheet.read(cx);
        let busy = sheet.is_fetching();
        let received = sheet.received();
        let error = sheet.error().cloned();
        let proposed = sheet.request().is_some();
        let details_open = sheet.details_open();
        let toggle_details = self.sheet.clone();
        let recovery = error.as_ref().and_then(|error| error.recovery);
        let detail = error.and_then(|error| error.detail);
        let content = if proposed {
            self.request_content(cx)
        } else {
            self.fields_content(busy, cx)
        };
        v_flex()
            .id("add-from-git")
            .track_focus(&self.focus)
            .role(Role::Group)
            .aria_label(ADD_TITLE)
            .gap(px(16.))
            .children(content)
            .when_some(received, |this, received| {
                this.child(Self::progress(&received, cx))
            })
            .when_some(recovery.filter(|_| !busy), |this, recovery| {
                this.child(self.recovery_button(recovery))
            })
            .when_some(detail, |this, detail| {
                this.child(
                    Collapsible::new()
                        .open(details_open)
                        .gap(px(8.))
                        .child(
                            app_button("add-from-git-details", ButtonRole::Neutral)
                                .aria_expanded(details_open)
                                .label(if details_open {
                                    "Hide details"
                                } else {
                                    "Show details"
                                })
                                .on_click(move |_, _, cx| {
                                    toggle_details.update(cx, AddFromGitSheet::toggle_details);
                                }),
                        )
                        .content(Self::mono(visible_text(&detail), cx)),
                )
            })
    }
}

/// The sheet's footer, Cancel (Decline for a proposed source) and Continue, which stays in view
/// while the body scrolls.
pub(crate) struct AddFromGitFooter {
    sheet: Entity<AddFromGitSheet>,
    controller: WeakEntity<LibrarySessionController>,
    _observe: Subscription,
}

impl AddFromGitFooter {
    pub(crate) fn new(
        sheet: Entity<AddFromGitSheet>,
        controller: WeakEntity<LibrarySessionController>,
        cx: &mut Context<Self>,
    ) -> Self {
        let observe = cx.observe(&sheet, |_, _, cx| cx.notify());
        Self {
            sheet,
            controller,
            _observe: observe,
        }
    }
}

impl Render for AddFromGitFooter {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let sheet = self.sheet.read(cx);
        let busy = sheet.is_fetching();
        let spinner = sheet.shows_spinner();
        let proposed = sheet.request().is_some();
        h_flex()
            .justify_end()
            .gap(px(8.))
            .child(
                app_button("add-from-git-cancel", ButtonRole::Neutral)
                    .label(if proposed { DECLINE } else { CANCEL })
                    .on_click(on_controller(
                        &self.controller,
                        if proposed {
                            LibrarySessionController::decline_add_from_git_request
                        } else {
                            LibrarySessionController::cancel_add_from_git
                        },
                    )),
            )
            .child(
                app_button("add-from-git-continue", ButtonRole::Primary)
                    .label(if spinner {
                        GETTING_FILES
                    } else if proposed {
                        REVIEW_FILES
                    } else {
                        CONTINUE
                    })
                    .loading(spinner)
                    .disabled(busy)
                    .on_click(on_controller(
                        &self.controller,
                        LibrarySessionController::continue_add_from_git,
                    )),
            )
    }
}
