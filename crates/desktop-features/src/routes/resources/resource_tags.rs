//! Tags: Filters › Tag, and tagging one Resource or the selection. A tag change is one mutation,
//! so one ledger operation, whatever it changes; it makes no version.

use super::ResourceRoute;
use crate::presenters::submission_error_message;
use crate::routes::library::library_collection_view::tag_popover::{
    TagAddHandler, TagToggleHandler, new_tag_input, render_tag_picker_body,
};
use crate::routes::library::library_route::LibraryRoute;
use crate::routes::library::tag_presenters::{TAG, tag_change_failed};
use crate::routes::resource_editor::controller::submit_resource_mutation;
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use domain::identifiers::ResourceId;
use engine::mutations::{LibraryMutation, TagChange};
use engine::queries::ResourceTagFilter;
use gpui::{Context, Entity, Subscription, WeakEntity, Window, div, prelude::*, px};
use gpui_component::{input::InputState, notification::Notification};
use runtime::outcomes::LibraryMutationUpdate;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

impl ResourceRoute {
    pub(crate) fn set_tag_filter(
        &mut self,
        filter: Option<ResourceTagFilter>,
        cx: &mut Context<Self>,
    ) {
        if self.library_route.read(cx).model().tag_filter == filter {
            return;
        }
        LibraryRoute::mutate(&self.library_route, cx, |route| {
            route.set_tag_filter(filter);
        });
        self.reset_query(cx);
    }

    /// Drops the filter once the Library no longer lists its tag.
    pub(crate) fn drop_vanished_tag_filter(&mut self, cx: &mut Context<Self>) {
        let route = self.library_route.read(cx);
        let Some(status) = route.model().library_status_read_model.as_deref() else {
            return;
        };
        let vanished = route
            .filtered_tag()
            .is_some_and(|tag| !status.tags.iter().any(|summary| summary.name == tag));
        if vanished {
            self.set_tag_filter(None, cx);
        }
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

    fn submit_tag_change(&self, change: TagChange, window: &mut Window, cx: &mut Context<Self>) {
        let operation = match submit_resource_mutation(
            &self.library,
            LibraryMutation::ChangeTags { change },
            cx,
        ) {
            Ok(operation) => operation,
            Err(error) => {
                crate::shell::native_sheet::push_host_notification(
                    window,
                    Notification::error(submission_error_message(error)),
                    cx,
                );
                return;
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
            let _ = cx.update(|window, cx| {
                crate::shell::native_sheet::push_host_notification(
                    window,
                    Notification::error(tag_change_failed(&reason)),
                    cx,
                );
            });
        });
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
            crate::routes::library::library_route::project_library_route_resources(
                library_route,
                cx,
            )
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
