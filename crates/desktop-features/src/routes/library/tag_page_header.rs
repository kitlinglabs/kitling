//! The head of a tag's page: the tag, how many
//! Resources carry it and what they cost at the start of every session, Turn off (or on) for its
//! Skills, Agents and Commands, and More with Rename tag and Remove tag. Built like a Project's
//! page head; the list under it is the Library filtered by the tag.

use crate::features::menu::{more_actions_button, view_item};
use crate::features::page_header::PageHeader;
use crate::features::resource_components::{power_icon, tag_icon};
use crate::routes::library::library_collection_view::{
    ResourceCollectionEvent, ResourceCollectionView,
};
use crate::routes::library::tag_presenters::{
    REMOVE_TAG, RENAME_TAG, TAG_MORE_ACTIONS, tag_page_summary, tag_switch,
};
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use desktop_ui::primitives::status::{Tone, muted_line, plain_status_line};
use engine::read_models::TagSummary;
use gpui::{AnyElement, App, Role, SharedString, WeakEntity, Window, prelude::*, px};
use gpui_component::{Disableable as _, h_flex, menu::DropdownMenu as _};

pub(crate) fn render_tag_page_header(
    tag: &TagSummary,
    busy: bool,
    view: WeakEntity<ResourceCollectionView>,
    cx: &App,
) -> AnyElement {
    let emit = {
        let view = view.clone();
        move |event: ResourceCollectionEvent| {
            let view = view.clone();
            move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
                let _ = view.update(cx, |_, cx| cx.emit(event.clone()));
            }
        }
    };
    let name = SharedString::from(domain::trust::visible_text(&tag.name));
    let summary = SharedString::from(tag_page_summary(tag));
    let more = more_actions_button("tag-page-more", TAG_MORE_ACTIONS, cx).dropdown_menu(
        move |popup, _: &mut Window, _| {
            popup
                .min_w(px(180.))
                .item(view_item(&view, RENAME_TAG, |_, _, cx| {
                    cx.emit(ResourceCollectionEvent::RenameTag);
                }))
                .item(view_item(&view, REMOVE_TAG, |_, _, cx| {
                    cx.emit(ResourceCollectionEvent::RemoveTag);
                }))
        },
    );
    let switch = tag_switch(tag).map(|switch| {
        let status = switch.status.map(SharedString::from);
        h_flex()
            .id("tag-page-switch")
            .role(Role::Group)
            .aria_label(switch.action.clone())
            .pt_1()
            .gap_2()
            .items_center()
            .when_some(status, |this, status| {
                this.child(
                    plain_status_line("tag-page-switch-status", status, Tone::Neutral, cx)
                        .text_sm(),
                )
            })
            .child(
                app_button("tag-page-turn-off", ButtonRole::Neutral)
                    .icon(power_icon())
                    .label(switch.action)
                    .disabled(busy)
                    .on_click(emit(ResourceCollectionEvent::SwitchTag {
                        turn_on: switch.turn_on,
                    })),
            )
    });
    PageHeader::new(
        "tag-page-header",
        format!("Tag {name}"),
        "tag-page-title",
        name,
        tag_icon(),
    )
    .action(more)
    .child(muted_line("tag-page-summary", summary, cx).min_w_0())
    .children(switch)
    .into_any_element()
}
