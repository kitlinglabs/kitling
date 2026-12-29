//! Tags: Filters › Tag, a tag's page with its Turn off,
//! Rename tag and Remove tag, and tagging the selection. A tag change is one mutation, so one
//! ledger operation, whatever it changes; it makes no version.

use super::ResourceRoute;
use super::turn_off::{Announce, Switch, TurnOffTarget};
use crate::presenters::submission_error_message;
use crate::routes::library::library_collection_view::tag_popover::{
    TagAddHandler, TagToggleHandler, new_tag_input, render_tag_picker_body,
};
use crate::routes::library::library_route::LibraryRoute;
use crate::routes::library::tag_presenters::{
    CANCEL, REMOVE_TAG, RENAME, RENAME_TAG, TAG, TAG_NAME, remove_tag_prompt, tag_change_failed,
};
use crate::routes::resource_editor::controller::submit_resource_mutation;
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use domain::identifiers::ResourceId;
use engine::mutations::{LibraryMutation, TagChange};
use engine::queries::ResourceTagFilter;
use engine::read_models::TagSummary;
use gpui::{
    Context, Entity, Focusable as _, PromptButton, PromptLevel, Role, Subscription, WeakEntity,
    Window, div, prelude::*, px,
};
use gpui_component::{
    input::{Input, InputState},
    notification::Notification,
};
use runtime::outcomes::LibraryMutationUpdate;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

/// A rename on its way, for the page of the tag it renames.
pub(super) struct TagRename {
    from: String,
    to: String,
}

impl ResourceRoute {
    pub(crate) fn set_tag_filter(
        &mut self,
        filter: Option<ResourceTagFilter>,
        page: bool,
        cx: &mut Context<Self>,
    ) {
        let model = self.library_route.read(cx).model();
        if model.tag_filter == filter && model.tag_page == (page && filter.is_some()) {
            return;
        }
        LibraryRoute::mutate(&self.library_route, cx, |route| {
            route.set_tag_filter(filter, page);
        });
        self.reset_query(cx);
    }

    pub(crate) fn show_tag_page(&mut self, tag: Option<String>, cx: &mut Context<Self>) {
        match tag {
            Some(tag) => self.set_tag_filter(Some(ResourceTagFilter::Tag(tag)), true, cx),
            None if self.library_route.read(cx).tag_page().is_some() => {
                self.set_tag_filter(None, false, cx);
            }
            None => {}
        }
    }

    pub(crate) fn leave_vanished_tag_page(&mut self, cx: &mut Context<Self>) {
        let route = self.library_route.read(cx);
        let Some(status) = route.model().library_status_read_model.as_deref() else {
            return;
        };
        let listed = |tag: &str| status.tags.iter().any(|summary| summary.name == tag);
        // The status that no longer lists the old name is the one after the rename.
        let renamed = self.tag_rename.take_if(|rename| !listed(&rename.from));
        let Some(tag) = route.tag_page().filter(|tag| !listed(tag)) else {
            return;
        };
        let next = renamed
            .filter(|rename| rename.from == tag && listed(&rename.to))
            .map(|rename| ResourceTagFilter::Tag(rename.to));
        let page = next.is_some();
        self.set_tag_filter(next, page, cx);
    }

    /// Renames a tag. Its page stays under the old name until the Library lists the new one, so
    /// a refused rename leaves the page as it was.
    fn change_tag_name(&mut self, rename: TagRename, window: &mut Window, cx: &mut Context<Self>) {
        let change = TagChange::Rename {
            tag: rename.from.clone(),
            to: rename.to.clone(),
        };
        if self.submit_tag_change(change, window, cx) {
            self.tag_rename = Some(rename);
        }
    }

    fn tag_change_refused(&mut self, change: &TagChange) {
        if let TagChange::Rename { tag, to } = change {
            self.tag_rename
                .take_if(|rename| rename.from == *tag && rename.to == *to);
        }
    }

    fn page_tag(&self, cx: &Context<Self>) -> Option<TagSummary> {
        let route = self.library_route.read(cx);
        let tag = route.tag_page()?;
        route
            .model()
            .library_status_read_model
            .as_deref()?
            .tags
            .iter()
            .find(|summary| summary.name == tag)
            .cloned()
    }

    /// The tag page's Turn off these N, Turn off the other N, or Turn on these N: acts once, on
    /// the tag's Skills, Agents and Commands now, never on an Instruction.
    pub(crate) fn switch_tag(&self, turn_on: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tag) = self.page_tag(cx) else {
            return;
        };
        let targets = tag
            .switchable
            .into_iter()
            .filter(|member| member.off == turn_on)
            .map(|member| TurnOffTarget {
                resource_id: member.resource_id,
                name: member.name,
                kind: member.kind,
            })
            .collect();
        self.turn_off_resources(
            targets,
            Switch::turning_on(turn_on),
            Announce::Refusals,
            window,
            cx,
        );
    }

    pub(crate) fn tag_resource(
        &self,
        resource_id: ResourceId,
        tag: &str,
        add: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tag = tag.to_owned();
        let change = if add {
            TagChange::Add {
                tag,
                resource_ids: vec![resource_id],
            }
        } else {
            TagChange::Remove {
                tag,
                resource_ids: vec![resource_id],
            }
        };
        self.submit_tag_change(change, window, cx);
    }

    pub(crate) fn open_row_tag_dialog(
        &self,
        resource_id: ResourceId,
        name: &str,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let route = cx.entity().downgrade();
        let library_route = self.library_route.clone();
        let title =
            gpui::SharedString::from(format!("{TAG} “{}”", domain::trust::visible_text(name)));
        let spec = crate::shell::native_sheet::NativeSheetSpec::without_body(
            move |_| title.clone(),
            gpui::size(px(360.), px(360.)),
        )
        .id("row-tag-sheet")
        .scrollable_body(true)
        .footer(|_, _| {
            div()
                .flex()
                .justify_end()
                .child(
                    app_button("close-row-tag-dialog", ButtonRole::Neutral)
                        .label("Done")
                        .on_click(|_, window, _| {
                            window.remove_window();
                        }),
                )
                .into_any_element()
        });
        // The tag field is made in the sheet's own window, so it has the caret there.
        let _ = crate::shell::native_sheet::open_native_sheet_with(
            window,
            cx,
            spec,
            move |spec, sheet_window, cx| {
                let picker = cx.new(|cx| {
                    RowTagDialog::new(resource_id, route, library_route, sheet_window, cx)
                });
                (spec.body_view(picker), ())
            },
        );
    }

    pub(crate) fn tag_selected(
        &self,
        tag: &str,
        add: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let resource_ids = self
            .selection
            .read(cx)
            .many_resources()
            .into_iter()
            .map(|selected| selected.target.resource_id)
            .collect::<Vec<_>>();
        if resource_ids.is_empty() {
            return;
        }
        let tag = tag.to_owned();
        let change = if add {
            TagChange::Add { tag, resource_ids }
        } else {
            TagChange::Remove { tag, resource_ids }
        };
        self.submit_tag_change(change, window, cx);
    }

    pub(crate) fn rename_tag(&self, window: &Window, cx: &mut Context<Self>) {
        let Some(tag) = self.page_tag(cx) else {
            return;
        };
        let route = cx.entity();
        let from = tag.name.clone();
        let spec = crate::shell::native_sheet::NativeSheetSpec::without_body(
            |_| RENAME_TAG.into(),
            gpui::size(px(380.), px(200.)),
        )
        .id("rename-tag-sheet")
        .footer(|_, _| {
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(
                    app_button("cancel-rename-tag", ButtonRole::Neutral)
                        .label(CANCEL)
                        .on_click(|_, window, cx| {
                            window.dispatch_action(Box::new(gpui_component::dialog::Cancel), cx);
                        }),
                )
                .child(
                    app_button("confirm-rename-tag", ButtonRole::Primary)
                        .label(RENAME)
                        .on_click(|_, window, cx| {
                            window.dispatch_action(
                                Box::new(gpui_component::dialog::Confirm { secondary: false }),
                                cx,
                            );
                        }),
                )
                .into_any_element()
        });
        // The name field is made in the sheet's own window, so it has the caret there.
        let _ = crate::shell::native_sheet::open_native_sheet_with(
            window,
            cx,
            spec,
            move |spec, sheet_window, cx| {
                let input = cx.new(|cx| {
                    InputState::new(sheet_window, cx)
                        .default_value(tag.name)
                        .placeholder(TAG_NAME)
                });
                let focused = input.clone();
                let body_input = input.clone();
                let spec = spec
                    .body(move |_, _| {
                        div()
                            .id("rename-tag-dialog")
                            .role(Role::Group)
                            .aria_label(RENAME_TAG)
                            .py_1()
                            .child(Input::new(&body_input).aria_label(TAG_NAME))
                            .into_any_element()
                    })
                    .on_ok(move |window, cx| {
                        let Some(to) = domain::identifiers::tag_name(&input.read(cx).value())
                        else {
                            input.update(cx, |input, cx| input.focus(window, cx));
                            return false;
                        };
                        let from = from.clone();
                        if to != from {
                            crate::shell::native_sheet::with_host_window(
                                window,
                                cx,
                                |host_window, cx| {
                                    route.update(cx, |route, cx| {
                                        let rename = TagRename { from, to };
                                        route.change_tag_name(rename, host_window, cx);
                                    });
                                },
                            );
                        }
                        true
                    })
                    .initial_focus(move |_, cx| Some(focused.read(cx).focus_handle(cx)));
                (spec, ())
            },
        );
    }

    pub(crate) fn remove_tag(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tag) = self.page_tag(cx) else {
            return;
        };
        let (title, detail) = remove_tag_prompt(&tag.name, tag.resource_count);
        let prompt = window.prompt(
            PromptLevel::Warning,
            &title,
            Some(&detail),
            &[PromptButton::cancel(CANCEL), PromptButton::ok(REMOVE_TAG)],
            cx,
        );
        cx.spawn_in(window, async move |route, cx| {
            if !matches!(prompt.await, Ok(1)) {
                return;
            }
            let _ = route.update_in(cx, |route, window, cx| {
                route.submit_tag_change(TagChange::Delete { tag: tag.name }, window, cx);
            });
        })
        .detach();
    }

    fn submit_tag_change(
        &self,
        change: TagChange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let operation = match submit_resource_mutation(
            &self.library,
            LibraryMutation::ChangeTags {
                change: change.clone(),
            },
            cx,
        ) {
            Ok(operation) => operation,
            Err(error) => {
                crate::shell::native_sheet::push_host_notification(
                    window,
                    Notification::error(submission_error_message(error)),
                    cx,
                );
                return false;
            }
        };
        crate::shell::native_sheet::detach_in_host(window, cx, async move |route, cx| {
            let answer = operation.answer().await;
            let accepted = route.update(cx, |route, cx| {
                route.library.read(cx).session().read(cx).accept(answer)
            });
            let reason = match accepted {
                Ok(Some(Ok(LibraryMutationUpdate::Error(error)))) => error.to_string(),
                Ok(Some(Err(_))) => String::new(),
                Ok(Some(Ok(LibraryMutationUpdate::Completed { .. })) | None) | Err(_) => return,
            };
            let _ = route.update(cx, |route, _| route.tag_change_refused(&change));
            let _ = cx.update(|window, cx| {
                crate::shell::native_sheet::push_host_notification(
                    window,
                    Notification::error(tag_change_failed(&reason)),
                    cx,
                );
            });
        });
        true
    }
}

struct RowTagDialog {
    resource_id: ResourceId,
    route: WeakEntity<ResourceRoute>,
    library_route: Entity<LibraryRoute>,
    input: Entity<InputState>,
    _subscriptions: Vec<Subscription>,
}

impl RowTagDialog {
    fn new(
        resource_id: ResourceId,
        route: WeakEntity<ResourceRoute>,
        library_route: Entity<LibraryRoute>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (input, input_sub) = new_tag_input(window, cx, Self::add_typed_tag);
        let route_sub = cx.observe(&library_route, |_, _, cx| cx.notify());
        Self {
            resource_id,
            route,
            library_route,
            input,
            _subscriptions: vec![input_sub, route_sub],
        }
    }

    fn add_typed_tag(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tag) = domain::identifiers::tag_name(&self.input.read(cx).value()) else {
            return;
        };
        self.input
            .update(cx, |input, cx| input.set_value("", window, cx));
        let resource_id = self.resource_id.clone();
        let _ = self.route.update(cx, |route, cx| {
            route.tag_resource(resource_id, &tag, true, window, cx);
        });
    }
}

impl gpui::Render for RowTagDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let library_route = self.library_route.read(cx);
        let row_tags: Vec<String> =
            crate::routes::library::library_route::project_library_route_resources(library_route)
                .page
                .as_ref()
                .and_then(|page| {
                    page.entries
                        .iter()
                        .find(|entry| entry.id == self.resource_id)
                })
                .map(|entry| entry.tags.clone())
                .or_else(|| {
                    self.route.upgrade().and_then(|route| {
                        route
                            .read(cx)
                            .selected_detail()
                            .filter(|detail| detail.resource.id == self.resource_id)
                            .map(|detail| detail.resource.tags.clone())
                    })
                })
                .unwrap_or_default();
        let counts: BTreeMap<String, usize> = row_tags.iter().map(|tag| (tag.clone(), 1)).collect();
        let mut all_tags = BTreeSet::new();
        if let Some(status) = library_route.model().library_status_read_model.as_deref() {
            for tag in &status.tags {
                all_tags.insert(tag.name.clone());
            }
        }
        for tag in &row_tags {
            all_tags.insert(tag.clone());
        }
        let tags: Vec<String> = all_tags.into_iter().collect();

        let route = self.route.clone();
        let resource_id = self.resource_id.clone();
        let on_toggle: TagToggleHandler = Rc::new(move |tag, add, window, cx| {
            let resource_id = resource_id.clone();
            let _ = route.update(cx, |route, cx| {
                route.tag_resource(resource_id, &tag, add, window, cx);
            });
        });
        let view = cx.weak_entity();
        let on_add_typed: TagAddHandler = Rc::new(move |window, cx| {
            let _ = view.update(cx, |this, cx| {
                this.add_typed_tag(window, cx);
            });
        });

        render_tag_picker_body(
            "row-tag",
            String::new(),
            &tags,
            &counts,
            1,
            &self.input,
            &on_toggle,
            on_add_typed,
            cx,
        )
    }
}

#[cfg(test)]
#[path = "resource_tags_tests.rs"]
mod tests;
