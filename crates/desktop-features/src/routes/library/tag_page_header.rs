//! The head of a tag's page (docs/library-control-plan.md, Phase 3, L4): the tag, how many
//! Resources carry it and what they cost at the start of every session, Turn off (or on) for its
//! Skills, Agents and Commands, and More with Rename tag and Remove tag. Built like a Project's
//! page head; the list under it is the Library filtered by the tag.

use crate::features::resource_components::{power_icon, tag_icon};
use crate::routes::library::library_collection_view::{
    ResourceCollectionEvent, ResourceCollectionView,
};
use crate::routes::library::tag_presenters::{
    REMOVE_TAG, RENAME_TAG, TAG_MORE_ACTIONS, tag_page_summary, tag_switch,
};
use desktop_ui::primitives::button::{ButtonRole, button as app_button, icon_button};
use engine::read_models::TagSummary;
use gpui::{AnyElement, App, Role, SharedString, WeakEntity, Window, div, prelude::*, px};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, StyledExt as _, h_flex,
    menu::{DropdownMenu as _, PopupMenuItem},
    v_flex,
};

/// The page head for `tag`; `busy` while a change of one of its Resources is in flight, which
/// holds its Turn off.
#[allow(clippy::too_many_lines)]
pub(crate) fn render_tag_page_header(
    tag: &TagSummary,
    busy: bool,
    view: WeakEntity<ResourceCollectionView>,
    cx: &App,
) -> AnyElement {
    let emit = move |event: ResourceCollectionEvent| {
        let view = view.clone();
        move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
            let _ = view.update(cx, |_, cx| cx.emit(event.clone()));
        }
    };
    let name = SharedString::from(domain::trust::visible_text(&tag.name));
    let summary = SharedString::from(tag_page_summary(tag));
    let title = h_flex()
        .gap_2()
        .min_w_0()
        .child(
            tag_icon()
                .flex_shrink_0()
                .text_color(cx.theme().muted_foreground),
        )
        .child(
            div()
                .id("tag-page-title")
                .test_support()
                .role(Role::Heading)
                .aria_level(1)
                .aria_label(name.clone())
                .min_w_0()
                .truncate()
                .text_lg()
                .font_semibold()
                .child(name.clone()),
        );
    let rename = emit(ResourceCollectionEvent::RenameTag);
    let remove = emit(ResourceCollectionEvent::RemoveTag);
    let more = icon_button(
        "tag-page-more",
        TAG_MORE_ACTIONS,
        Icon::new(IconName::Ellipsis),
        cx,
    )
    .dropdown_menu(move |popup, _: &mut Window, _| {
        let rename = rename.clone();
        let remove = remove.clone();
        popup
            .min_w(px(180.))
            .item(
                PopupMenuItem::new(RENAME_TAG).on_click(move |event, window, cx| {
                    rename(event, window, cx);
                }),
            )
            .item(
                PopupMenuItem::new(REMOVE_TAG).on_click(move |event, window, cx| {
                    remove(event, window, cx);
                }),
            )
    });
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
                    div()
                        .id("tag-page-switch-status")
                        .test_support()
                        .role(Role::Status)
                        .aria_label(status.clone())
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(status),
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
    v_flex()
        .id("tag-page-header")
        .test_support()
        .role(Role::Group)
        .aria_label(format!("Tag {name}"))
        .w_full()
        .gap_1()
        .px_4()
        .pt_3()
        .pb_3()
        .border_b_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().background)
        .child(
            h_flex()
                .w_full()
                .justify_between()
                .gap_2()
                .child(title)
                .child(more),
        )
        .child(
            div()
                .id("tag-page-summary")
                .test_support()
                .role(Role::Label)
                .aria_label(summary.clone())
                .min_w_0()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(summary),
        )
        .children(switch)
        .into_any_element()
}
