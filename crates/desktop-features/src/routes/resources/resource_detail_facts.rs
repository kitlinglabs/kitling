//! The detail pane's facts: its Source (with the plugins that provide it), Versions, Tags and
//! Permissions, then the exceptions the name and body do not show (where it is missing,
//! decisions waiting, the user's own copies). The files behind them are listed only when More
//! actions → Show files asks for them. The follow banner above the facts lives here too.

use super::{
    Banner, ResourceDetailEvent, ResourceDetailView, VERSION_HISTORY_LABEL, banner_action,
    emit_on_click,
};
use crate::features::harness_icons::icon as harness_icon;
use crate::features::resource_components::power_icon;
use crate::routes::library::harness_line::SET_UP_HARNESSES;
use crate::routes::library::library_collection_view::tag_popover::{
    TagAddHandler, TagToggleHandler, render_tag_picker_body,
};
use crate::routes::library::source_presenters::{SourceAction, SourceLine};
use crate::routes::library::tag_presenters::{ADD_TAG_LABEL, ADD_TAG_PROMPT, TAGS, open_tag_label};
use crate::routes::resources::resource_inspector::ResourceInspectorView;
use crate::routes::resources::resource_presenters::{
    COPIED, COPY_COMMAND, COPY_EDITED, COPY_REMOVED, CopyAsk, CopyAskAction, DeliveryException,
    FollowBanner, InstallationFact, KEEP_THEIRS, OPEN_OTHER_RESOURCE, OwnCopies, PluginLine,
    PluginLineState, REMOVE_COPY, REMOVING_COPY, ResourceLocation, SHOW_COPY_IN_FINDER, TURN_ON,
    TakenFileChoice, USE_KITLINGS_VERSION, USE_UPDATE, delivery_exception_copy, resource_locations,
    resource_locations_label, unnamed_attention,
};
use desktop_ui::primitives::button::{
    ButtonRole, CONTROL_HEIGHT, button as app_button, icon_button, quiet_button, tag_button,
};
use desktop_ui::primitives::feedback::busy_indicator;
use desktop_ui::primitives::status::announce;
use desktop_ui::primitives::status::{Tone, status_line};
use gpui::{
    AnyElement, App, Entity, Pixels, Role, SharedString, WeakEntity, Window, div, prelude::*, px,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
    collapsible::Collapsible, h_flex, input::InputState, popover::Popover, skeleton::Skeleton,
    tooltip::Tooltip, v_flex,
};
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;

/// State for the detail pane's inline tag picker popover.
#[derive(Clone)]
pub(super) struct DetailTagPicker {
    pub(super) resource_id: domain::identifiers::ResourceId,
    /// All tags in the Library (plus any on this Resource), in order.
    pub(super) library_tags: Arc<[String]>,
    pub(super) open: bool,
    pub(super) input: Option<Entity<InputState>>,
}

/// One row of harness marks, then the files when Show files is on.
#[derive(IntoElement)]
pub(super) struct FactsStrip {
    /// How Claude Code invokes this Resource (`/kitling:<slug>` or `kitling:<slug>`). `None` for
    /// Instructions, which have no invocation command.
    pub(super) invocation: Option<SharedString>,
    /// "3 versions · changed 2m ago": opens the version history. None until the count is read,
    /// when the row keeps its place with a placeholder.
    pub(super) versions: Option<String>,
    /// The Resource's tags: a row of chips, each opening its tag's page, then Add tag.
    pub(super) tags: Arc<[String]>,
    /// State for the inline tag picker popover alongside the tag chips.
    pub(super) tag_picker: DetailTagPicker,
    /// The marketplaces the Skill was added to, one row each, under Versions.
    pub(super) publications: Vec<PublicationRow>,
    pub(super) facts: Arc<[InstallationFact]>,
    /// The source the Resource follows, as one status line.
    pub(super) source_line: Option<SourceLine>,
    /// It was installed without the tool permissions it asks for: the Permissions row.
    pub(super) declined_permissions: bool,
    /// The Resource is off: its line leads, and the delivery lines below it go, since no
    /// harness gets it.
    pub(super) off_line: Option<OffLine>,
    /// Labels of the Targets deselected at install.
    pub(super) excluded_targets: Arc<[String]>,
    /// Targets an enabled harness plugin provides (S4b), named in the Source row.
    pub(super) plugin_lines: Vec<PluginLine>,
    /// "Claude Code already has a CLAUDE.md": Targets whose instruction file is taken.
    pub(super) taken_files: Arc<[SharedString]>,
    /// "Claude Code has its own copy": the user's own copies automatic delivery leaves alone.
    pub(super) taken_copies: TakenCopies,
    /// "Codex is using AGENTS.override.md instead": Targets whose Harness reads an override.
    pub(super) override_files: Arc<[SharedString]>,
    /// A Harness did not get the current version as it is.
    pub(super) exception: Option<DeliveryException>,
    /// Opens the version history on an outside change.
    pub(super) view: WeakEntity<ResourceDetailView>,
    /// The Library's line beside the details already says no AI harness gets anything.
    pub(super) library_says_no_harness: bool,
    /// Owns whether the files are shown.
    pub(super) inspector: Entity<ResourceInspectorView>,
}

impl RenderOnce for FactsStrip {
    #[allow(clippy::too_many_lines)]
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            invocation,
            versions,
            tags,
            tag_picker,
            publications,
            facts,
            source_line,
            declined_permissions,
            off_line,
            excluded_targets,
            plugin_lines,
            taken_files,
            taken_copies,
            override_files,
            exception,
            view,
            library_says_no_harness,
            inspector,
        } = self;
        let is_dark = cx.theme().mode.is_dark();
        let (expanded, invocation_copied) = {
            let inspector = inspector.read(cx);
            (
                inspector.locations_expanded(),
                inspector.invocation_copied(),
            )
        };
        let locations = resource_locations(&facts);
        // Off, no harness gets the Resource on purpose: its line says where a copy stays, and
        // nothing about delivery waits for the user.
        let on = off_line.is_none();
        // An edited copy is named on its taken copy line, and the exception line names its own
        // copies: the count is for the rest.
        let attention = unnamed_attention(&facts, &taken_copies.targets, exception.as_ref());
        // A harness that loads the Resource from a plugin has it (S4b). While no harness gets
        // the Library at all, the Library's own line says so once, not every Resource.
        let installed_nowhere =
            facts.is_empty() && plugin_lines.is_empty() && !library_says_no_harness;
        let permissions = on && declined_permissions;
        // Every label column widens to fit Permissions when it shows, so the values line up.
        let labels = px(if permissions {
            WIDE_FACT_LABEL_WIDTH
        } else {
            FACT_LABEL_WIDTH
        });

        v_flex()
            .id("resource-facts")
            .debug_selector(|| "resource-facts".to_owned())
            .role(Role::Group)
            .aria_label("Installation")
            .w_full()
            .gap_1p5()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .when_some(off_line, |this, line| {
                this.child(off_line_row(line, view.clone(), cx))
            })
            // Every enabled harness has every Resource, so the row speaks only of exceptions.
            .when(on && (installed_nowhere || attention > 0), |this| {
                // A Target the user deselected offers its own Send below; otherwise no harness
                // is enabled, and enabling one is the way on.
                let set_up =
                    (installed_nowhere && excluded_targets.is_empty()).then(|| view.clone());
                this.child(identity_row(attention, installed_nowhere, set_up, cx))
            })
            .when_some(invocation, |this, command| {
                this.child(invocation_row(
                    command,
                    invocation_copied,
                    labels,
                    &view,
                    cx,
                ))
            })
            .map(|this| {
                // Off, no harness loads it, so no plugin provides it anywhere.
                let plugins = if on {
                    plugin_lines
                        .into_iter()
                        .enumerate()
                        .map(|(index, line)| {
                            plugin_line(index, line, view.clone(), &inspector, cx)
                                .into_any_element()
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                if source_line.is_none() && plugins.is_empty() {
                    return this;
                }
                this.child(fact_row(
                    "resource-source-fact-value",
                    "Source",
                    labels,
                    source_value(source_line, plugins, view.clone(), cx),
                ))
            })
            .child(versions_row(versions, labels, &view, cx))
            .child(tags_row(&tags, tag_picker, labels, &view, cx))
            .when(permissions, |this| {
                this.child(permissions_row(labels, view.clone(), cx))
            })
            .children(
                publications
                    .into_iter()
                    .enumerate()
                    .map(|(index, row)| publication_row(index, row, labels, &view, cx)),
            )
            .when(on, |this| {
                let own_lines = taken_copies
                    .own
                    .as_ref()
                    .map_or(&[][..], |own| own.lines.as_slice());
                this.children(
                    excluded_targets
                        .iter()
                        .enumerate()
                        .map(|(index, label)| excluded_line(index, label, view.clone())),
                )
                .children(
                    taken_files
                        .iter()
                        .enumerate()
                        .map(|(index, text)| taken_file_line(index, text.clone(), &view)),
                )
                .when_some(taken_copies.own.clone(), |this, own| {
                    let open = inspector.read(cx).own_copies_open();
                    this.child(own_copies_banner(
                        &own,
                        &taken_copies.lines,
                        open,
                        &view,
                        &inspector,
                        cx,
                    ))
                })
                .children(
                    taken_copies
                        .lines
                        .iter()
                        .enumerate()
                        .filter(|(index, _)| !own_lines.iter().any(|(own, _)| own == index))
                        .map(|(index, line)| taken_copy_line(index, line, None, &view, cx)),
                )
                .children(
                    override_files
                        .iter()
                        .enumerate()
                        .map(|(index, text)| override_file_line(index, text.clone())),
                )
                .when_some(exception, |this, exception| {
                    this.child(exception_line(&exception, view, cx))
                })
            })
            .when(expanded && !locations.is_empty(), |this| {
                this.child(div().child(resource_locations_label(&locations)))
                    .child(Locations { locations, is_dark })
            })
    }
}

/// The Off line as the details show it.
#[derive(Clone, Debug)]
pub(super) struct OffLine {
    /// "Off · in your Library only", or "Off · Cursor still has your own copy".
    pub(super) text: SharedString,
    /// A change of this Resource is in flight, so Turn on waits.
    pub(super) busy: bool,
}

/// "⏻ Off · in your Library only · Turn on": the first line of an Off Resource's facts. The
/// power symbol leads; the words carry the meaning.
fn off_line_row(line: OffLine, view: WeakEntity<ResourceDetailView>, cx: &App) -> impl IntoElement {
    h_flex()
        .id("resource-off")
        .test_support()
        .role(Role::Group)
        .aria_label(line.text.clone())
        .flex_wrap()
        .items_center()
        .gap_2()
        .child(
            h_flex()
                .min_w_0()
                .items_center()
                .gap_1p5()
                .text_color(cx.theme().foreground)
                .child(power_icon().size_3p5())
                .child(div().min_w_0().child(line.text)),
        )
        .child(
            app_button("resource-turn-on", ButtonRole::Neutral)
                .label(TURN_ON)
                .xsmall()
                .disabled(line.busy)
                .on_click(emit_on_click(view, ResourceDetailEvent::TurnOn)),
        )
}

/// One Marketplace row as the details show it.
#[derive(Clone, Debug)]
pub(super) struct PublicationRow {
    pub(super) line: crate::routes::library::publications::PublicationLine,
    /// Its action runs.
    pub(super) busy: bool,
    /// Its last action changed nothing, in words.
    pub(super) failure: Option<String>,
}

/// "team-plugins · waiting for you to commit", or a state that needs the user with its one
/// action ("team-plugins has an older version · Update it there"). A flagged state is said in
/// words beside a warning mark, never by colour alone.
fn publication_row(
    index: usize,
    row: PublicationRow,
    labels: Pixels,
    view: &WeakEntity<ResourceDetailView>,
    cx: &App,
) -> AnyElement {
    let PublicationRow {
        line,
        busy,
        failure,
    } = row;
    let text = SharedString::from(line.text.clone());
    let value = v_flex()
        .min_w_0()
        .gap_1()
        .child(
            h_flex()
                .id(("resource-publication-line", index))
                .test_support()
                .role(Role::Status)
                .aria_label(text.clone())
                .child(announce(("resource-publication-line", index), text.clone()))
                .items_center()
                .gap_2()
                .min_w_0()
                .when(line.flagged, |this| {
                    this.child(
                        Icon::new(IconName::TriangleAlert)
                            .size_3()
                            .flex_none()
                            .text_color(cx.theme().warning),
                    )
                })
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .when(line.flagged, |this| {
                            this.font_medium().text_color(cx.theme().foreground)
                        })
                        .child(text),
                )
                .when_some(line.action, |this, action| {
                    let view = view.clone();
                    this.child(
                        app_button(("resource-publication-action", index), ButtonRole::Neutral)
                            .label(action.label())
                            .xsmall()
                            .loading(busy)
                            .disabled(busy)
                            .on_click(move |_, _, cx| {
                                let _ = view.update(cx, |_, cx| {
                                    cx.emit(ResourceDetailEvent::Publication(index, action));
                                });
                            }),
                    )
                }),
        )
        .when_some(failure, |this, failure| {
            let failure = SharedString::from(failure);
            this.child(
                div()
                    .id(("resource-publication-failed", index))
                    .test_support()
                    .role(Role::Status)
                    .aria_label(failure.clone())
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(failure),
            )
        });
    h_flex()
        .items_start()
        .gap_2()
        .min_w_0()
        .child(div().flex_none().w(labels).child(MARKETPLACE_LABEL))
        .child(div().flex_1().min_w_0().child(value))
        .into_any_element()
}

/// The Marketplace row's label: short enough for the facts' label column.
const MARKETPLACE_LABEL: &str = "Shared";

/// The width of a fact's label, so the values line up; the wider one fits Permissions.
const FACT_LABEL_WIDTH: f32 = 64.;
const WIDE_FACT_LABEL_WIDTH: f32 = 76.;

/// One fact: its muted label in a column `labels` wide, then its value. `value_id` names the
/// value's cell. The cell is a row, so a value such as the Versions text keeps its own width and
/// starts right after the label; in a plain block it would stretch and centre its words in the
/// space left.
fn fact_row(
    value_id: &'static str,
    label: &'static str,
    labels: Pixels,
    value: impl IntoElement,
) -> impl IntoElement {
    h_flex()
        .items_center()
        .gap_2()
        .min_w_0()
        .child(div().flex_none().w(labels).child(label))
        .child(
            h_flex()
                .id(value_id)
                .test_support()
                .flex_1()
                .min_w_0()
                .child(value),
        )
}

/// The Command row: the invocation command (e.g. `/kitling:review`) in monospace with a one-click
/// copy button and brief "Copied" confirmation.
fn invocation_row(
    command: SharedString,
    copied: bool,
    labels: Pixels,
    view: &WeakEntity<ResourceDetailView>,
    cx: &App,
) -> impl IntoElement {
    let copy_button = if copied {
        icon_button(
            "resource-copy-invocation",
            COPIED,
            Icon::new(IconName::Check).text_color(cx.theme().success),
            cx,
        )
    } else {
        icon_button("resource-copy-invocation", COPY_COMMAND, IconName::Copy, cx)
    }
    .xsmall()
    .on_click(emit_on_click(
        view.clone(),
        ResourceDetailEvent::CopyInvocation,
    ));
    fact_row(
        "resource-invocation-fact-value",
        "Command",
        labels,
        h_flex()
            .items_center()
            .gap_1()
            .min_w_0()
            .child(
                div()
                    .id("resource-invocation-fact")
                    .test_support()
                    .role(Role::Label)
                    .aria_label(command.clone())
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_color(cx.theme().foreground)
                    .min_w_0()
                    .truncate()
                    .child(command),
            )
            .child(copy_button),
    )
}

/// The Tags row: one soft pill per tag (opening its tag page), then a quiet way to the shared
/// tag picker on this Resource: "Add tag…" in muted words while it has no tag, a borderless `+`
/// after its tags.
fn tags_row(
    tags: &[String],
    picker: DetailTagPicker,
    labels: Pixels,
    view: &WeakEntity<ResourceDetailView>,
    cx: &App,
) -> impl IntoElement {
    let counts: BTreeMap<String, usize> = tags.iter().map(|tag| (tag.clone(), 1)).collect();
    let trigger = if tags.is_empty() {
        quiet_button("resource-detail-tag-trigger", cx)
            .label(ADD_TAG_PROMPT)
            .accessibility_label(ADD_TAG_LABEL)
    } else {
        icon_button(
            "resource-detail-tag-trigger",
            ADD_TAG_LABEL,
            IconName::Plus,
            cx,
        )
    }
    .xsmall();
    let open_view = view.clone();
    let toggle_view = view.clone();
    let add_view = view.clone();
    let resource_id = picker.resource_id;
    let library_tags = picker.library_tags;
    let input = picker.input;
    let add_tag_popover = Popover::new("resource-detail-tag-popover")
        .open(picker.open)
        .anchor(gpui::Anchor::TopLeft)
        .on_open_change(move |open, window, cx| {
            let _ = open_view.update(cx, |this, cx| {
                if *open {
                    this.open_tag_popover(resource_id.clone(), window, cx);
                } else {
                    this.close_tag_popover(cx);
                }
            });
        })
        .trigger(trigger)
        .content(move |_, _, cx| {
            let Some(input) = &input else {
                return div().into_any_element();
            };
            let toggle_view = toggle_view.clone();
            let on_toggle: TagToggleHandler = Rc::new(move |tag, add, _, cx| {
                let _ = toggle_view.update(cx, |_, cx| {
                    cx.emit(ResourceDetailEvent::ChangeTag { tag, add });
                });
            });
            let add_view = add_view.clone();
            let on_add_typed: TagAddHandler = Rc::new(move |window, cx| {
                let _ = add_view.update(cx, |this, cx| {
                    this.add_typed_tag(window, cx);
                });
            });
            render_tag_picker_body(
                "resource-detail",
                TAGS.to_owned(),
                &library_tags,
                &counts,
                1,
                input,
                &on_toggle,
                on_add_typed,
                cx,
            )
        });
    fact_row(
        "resource-tags-fact-value",
        TAGS,
        labels,
        h_flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .children(tags.iter().enumerate().map(|(index, tag)| {
                tag_button(("resource-tag", index))
                    .label(domain::trust::visible_text(tag))
                    .accessibility_label(open_tag_label(tag))
                    .on_click(emit_on_click(
                        view.clone(),
                        ResourceDetailEvent::ShowTag(index),
                    ))
            }))
            .child(add_tag_popover),
    )
}

/// The Versions row: "3 versions · changed 2m ago ›", one quiet button that opens Version
/// history; its tooltip says so. Every Resource has a version, so the row is always there: until
/// its count is read a quiet bar as tall as the button holds the place, and the body does not
/// move when the count arrives.
fn versions_row(
    versions: Option<String>,
    labels: Pixels,
    view: &WeakEntity<ResourceDetailView>,
    cx: &App,
) -> impl IntoElement {
    fact_row(
        "resource-versions-fact-value",
        "Versions",
        labels,
        versions.map_or_else(
            || versions_placeholder(cx),
            |versions| {
                quiet_button("resource-versions-fact", cx)
                    .label(versions)
                    .tooltip(VERSION_HISTORY_LABEL)
                    .child(Icon::new(IconName::ChevronRight).xsmall())
                    .xsmall()
                    .min_w_0()
                    .on_click(emit_on_click(
                        view.clone(),
                        ResourceDetailEvent::ShowVersionHistory,
                    ))
                    .into_any_element()
            },
        ),
    )
}

/// See changes' glyph: a file with + and −.
const SEE_CHANGES_ICON_PATH: &str = "ui/file-diff.svg";

/// See changes (L5): an icon button whose tooltip is its accessible name, opening Version
/// history on what the last update changed, or on the waiting update.
fn see_changes_button(
    id: &'static str,
    see: crate::routes::library::source_presenters::SeeChanges,
    view: WeakEntity<ResourceDetailView>,
    cx: &App,
) -> impl IntoElement {
    use crate::routes::library::source_presenters::{SEE_CHANGES, SeeChanges};
    let event = match see {
        SeeChanges::AppliedUpdate => ResourceDetailEvent::SeeAppliedChanges,
        SeeChanges::WaitingUpdate => ResourceDetailEvent::SeeWaitingUpdate,
    };
    icon_button(
        id,
        SEE_CHANGES,
        Icon::empty().path(SEE_CHANGES_ICON_PATH),
        cx,
    )
    .xsmall()
    .on_click(emit_on_click(view, event))
}

/// Stands in for the Versions button while the count is read: a muted bar in a box as tall as
/// the button, so the strip keeps its height. It is not a control and says
/// nothing, since there is nothing yet to open or announce.
fn versions_placeholder(cx: &App) -> AnyElement {
    h_flex()
        .h(px(CONTROL_HEIGHT))
        .items_center()
        .child(
            Skeleton::new()
                .secondary()
                .w(px(VERSIONS_PLACEHOLDER_WIDTH))
                .h_3()
                .rounded(cx.theme().radius),
        )
        .into_any_element()
}

/// About as wide as "2 versions · changed just now ›".
const VERSIONS_PLACEHOLDER_WIDTH: f32 = 160.;

/// The banner over the facts when the source's updates wait (`follow_banner`): what happened in
/// words, then Use update (the page's primary) and Resume updates as the state offers them.
pub(super) fn render_follow_banner(
    banner: FollowBanner,
    view: &WeakEntity<ResourceDetailView>,
    cx: &App,
) -> AnyElement {
    let FollowBanner {
        title,
        body,
        use_update,
        resume,
        see_changes,
    } = banner;
    h_flex()
        .id("resource-follow-banner")
        .test_support()
        .role(Role::Status)
        .aria_label(format!("{title}. {body}"))
        .w_full()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_3()
        .px_3()
        .py_2()
        .rounded_lg()
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().secondary)
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_0p5()
                .child(div().text_sm().font_medium().child(title))
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(body),
                ),
        )
        .child(
            h_flex()
                .flex_none()
                .items_center()
                .gap_2()
                .when(see_changes, |this| {
                    this.child(see_changes_button(
                        "resource-follow-banner-see-changes",
                        crate::routes::library::source_presenters::SeeChanges::WaitingUpdate,
                        view.clone(),
                        cx,
                    ))
                })
                .when(resume, |this| {
                    this.child(
                        app_button("resource-follow-banner-resume", ButtonRole::Neutral)
                            .label(crate::routes::library::source_presenters::RESUME_UPDATES)
                            .on_click(banner_action(
                                view.clone(),
                                Banner::Follow,
                                ResourceDetailEvent::ResumeUpdates,
                            )),
                    )
                })
                .when(use_update, |this| {
                    this.child(
                        app_button("resource-follow-banner-use-update", ButtonRole::Primary)
                            .label(USE_UPDATE)
                            .on_click(banner_action(
                                view.clone(),
                                Banner::Follow,
                                ResourceDetailEvent::UseSourceUpdate,
                            )),
                    )
                }),
        )
        .into_any_element()
}

/// The banner over the facts while the skill's update waits on its eval check (E12): a spinner
/// while the check runs, what it runs or found, then its buttons (See cases, Run check again,
/// Use the update anyway) as the state offers them.
pub(super) fn render_update_check_banner(
    banner: crate::routes::evals::waiting_update::UpdateCheckBanner,
    view: &WeakEntity<ResourceDetailView>,
    cx: &App,
) -> AnyElement {
    use crate::routes::evals::waiting_update::{UpdateCheckAction, UpdateCheckBanner};
    let UpdateCheckBanner {
        title,
        body,
        checking,
        actions,
    } = banner;
    h_flex()
        .id("resource-update-check-banner")
        .test_support()
        .role(Role::Status)
        .aria_label(format!("{title}. {body}"))
        .w_full()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_3()
        .px_3()
        .py_2()
        .rounded_lg()
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().secondary)
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .items_start()
                .gap_2()
                .when(checking, |this| {
                    this.child(
                        div()
                            .pt_0p5()
                            .child(gpui_component::spinner::Spinner::new().xsmall()),
                    )
                })
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_0p5()
                        .child(div().text_sm().font_medium().child(title))
                        .child(
                            div()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(body),
                        ),
                ),
        )
        .when(!actions.is_empty(), |this| {
            this.child(
                h_flex()
                    .flex_none()
                    .gap_2()
                    .children(actions.into_iter().map(|action| {
                        let (id, event) = match action {
                            UpdateCheckAction::SeeCases => (
                                "resource-update-check-see-cases",
                                ResourceDetailEvent::SeeEvalCases,
                            ),
                            UpdateCheckAction::RunCheckAgain => (
                                "resource-update-check-run-again",
                                ResourceDetailEvent::RunEvalCheckAgain,
                            ),
                            UpdateCheckAction::UseUpdateAnyway => (
                                "resource-update-check-use-update",
                                ResourceDetailEvent::UseSourceUpdate,
                            ),
                        };
                        app_button(id, ButtonRole::Neutral)
                            .label(action.label())
                            .on_click(banner_action(view.clone(), Banner::Follow, event))
                    })),
            )
        })
        .into_any_element()
}

/// The banner over the facts while the Resource waits for a yes on more tools: who asks for
/// what, the tools, a line saying what already happened, then Don't allow and Allow.
pub(super) fn render_request_banner(
    banner: crate::routes::library::request_presenters::RequestBanner,
    view: &WeakEntity<ResourceDetailView>,
    cx: &App,
) -> AnyElement {
    use crate::routes::library::install_sheet_presenters::{ALLOW, DONT_ALLOW};
    use crate::routes::library::request_presenters::{ANSWER_FAILED, RequestBanner};
    let RequestBanner {
        title,
        asks,
        note,
        answering,
        failed,
    } = banner;
    // The group is named by its title alone; its lines and buttons announce themselves.
    v_flex()
        .id("resource-request-banner")
        .test_support()
        .role(Role::Group)
        .aria_label(title.clone())
        .w_full()
        .gap_2()
        .px_3()
        .py_2()
        .rounded_lg()
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().secondary)
        .child(
            div()
                .id("resource-request-title")
                .test_support()
                .role(Role::Label)
                .aria_label(title.clone())
                .text_sm()
                .font_medium()
                .child(title),
        )
        .child(
            v_flex()
                .id("resource-request-asks")
                .test_support()
                .role(Role::Label)
                .aria_label(asks.join(", "))
                .gap_0p5()
                .text_sm()
                .children(asks.into_iter().map(|ask| div().min_w_0().child(ask))),
        )
        .child(
            div()
                .id("resource-request-note")
                .test_support()
                .role(Role::Label)
                .aria_label(note.clone())
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(note),
        )
        .when(failed, |this| {
            this.child(
                div()
                    .id("resource-request-failed")
                    .test_support()
                    .role(Role::Status)
                    .aria_label(ANSWER_FAILED)
                    .text_sm()
                    .text_color(cx.theme().danger)
                    .child(ANSWER_FAILED),
            )
        })
        .child(
            h_flex()
                .gap_2()
                .child(
                    app_button("resource-request-dont-allow", ButtonRole::Neutral)
                        .label(DONT_ALLOW)
                        .disabled(answering)
                        .on_click(banner_action(
                            view.clone(),
                            Banner::Request,
                            ResourceDetailEvent::DontAllowRequest,
                        )),
                )
                .child(
                    app_button("resource-request-allow", ButtonRole::Primary)
                        .label(ALLOW)
                        .loading(answering)
                        .disabled(answering)
                        .on_click(banner_action(
                            view.clone(),
                            Banner::Request,
                            ResourceDetailEvent::AllowRequest,
                        )),
                ),
        )
        .into_any_element()
}

/// The identity row's line for a Resource no AI harness has.
const INSTALLED_NOWHERE: &str = "Not installed in any AI harness";

/// The first row, shown only for an exception: that the Resource is installed nowhere (with
/// Set up harnesses when `set_up` is given), and how many copies need attention.
fn identity_row(
    attention: usize,
    installed_nowhere: bool,
    set_up: Option<WeakEntity<ResourceDetailView>>,
    cx: &App,
) -> impl IntoElement {
    h_flex()
        .id("resource-identity-row")
        .test_support()
        .role(Role::Group)
        .aria_label("Availability")
        .flex_wrap()
        .items_center()
        .gap_x_3()
        .gap_y_1()
        .when(installed_nowhere, |this| {
            this.child(
                div()
                    .id("resource-installed-in-none")
                    .test_support()
                    .role(Role::Label)
                    .aria_label(INSTALLED_NOWHERE)
                    .child(INSTALLED_NOWHERE),
            )
        })
        .when_some(set_up, |this, view| {
            this.child(
                // It leads to Settings' Harnesses page.
                app_button("resource-set-up-harnesses", ButtonRole::Neutral)
                    .label(SET_UP_HARNESSES)
                    .xsmall()
                    .on_click(emit_on_click(view, ResourceDetailEvent::SetUpHarnesses)),
            )
        })
        .when(attention > 0, |this| {
            let attention: SharedString = if attention == 1 {
                "1 needs attention".into()
            } else {
                format!("{attention} need attention").into()
            };
            this.child(
                div()
                    .id("resource-attention")
                    .test_support()
                    .role(Role::Status)
                    .aria_label(attention.clone())
                    .font_medium()
                    .text_color(cx.theme().warning)
                    .child(attention),
            )
        })
}

/// The Source row's value: the source line, then each harness plugin that provides the
/// Resource after a dot ("acme/skills · Claude Code plugin ⓘ"); only the plugins when it
/// follows no source.
fn source_value(
    line: Option<SourceLine>,
    plugins: Vec<AnyElement>,
    view: WeakEntity<ResourceDetailView>,
    cx: &App,
) -> AnyElement {
    match line {
        Some(line) => source_status_line(line, plugins, view, cx).into_any_element(),
        None => h_flex()
            .min_w_0()
            .flex_wrap()
            .items_center()
            .gap_2()
            .children(with_separators(plugins, false))
            .into_any_element(),
    }
}

/// `parts`, each after a dot ("· Claude Code plugin ⓘ"), the first one too when `leading`. The
/// dot sits as close to the words before it as to its part, as in the source line's own text.
fn with_separators(parts: Vec<AnyElement>, leading: bool) -> Vec<AnyElement> {
    parts
        .into_iter()
        .enumerate()
        .map(|(index, part)| {
            if leading || index > 0 {
                h_flex()
                    .min_w_0()
                    .items_center()
                    .gap_1()
                    .ml(px(-SEPARATOR_PULL))
                    .child(div().flex_none().child("·"))
                    .child(part)
                    .into_any_element()
            } else {
                part
            }
        })
        .collect()
}

/// How far a dot pulls back into the 8 px gap before it, leaving the 4 px it keeps after it.
const SEPARATOR_PULL: f32 = 4.;

/// The source line (S4a): "✓ acme/skills · Up to date", "acme/skills · Update available" with
/// Update as the page's primary, "⚑ acme/skills · Unavailable · Try again", "⚑ … ·
/// Folder moved · Change source folder", "… · Offline · Checked 2h ago", or "… · Checking";
/// then `plugins`, each after a dot.
#[allow(clippy::too_many_lines)] // One line and its actions, read top to bottom.
fn source_status_line(
    line: SourceLine,
    plugins: Vec<AnyElement>,
    view: WeakEntity<ResourceDetailView>,
    cx: &App,
) -> impl IntoElement {
    // A busy Open marketplace shows on its button; any other busy line is a check.
    let opening = line.busy && line.action == Some(SourceAction::OpenMarketplace);
    // Add or Skip on new skills shows on its buttons too.
    let answering = line.busy && line.action == Some(SourceAction::AddNewMembers);
    let status = line.status.clone();
    let failure = line.failure;
    let note = line.note;
    let see_changes = line.see_changes;
    let see_view = view.clone();
    // The mark (✓, ⚑, ‖) is decoration: the words already say what it stands for.
    let spoken = line
        .text
        .strip_prefix(line.mark)
        .unwrap_or(&line.text)
        .to_owned();
    let row = h_flex()
        .id("resource-source-line")
        .test_support()
        .role(Role::Status)
        .aria_label(SharedString::from(spoken.clone()))
        .child(announce("resource-source-line", spoken))
        .items_center()
        .gap_2()
        .when(line.busy && !opening && !answering, |this| {
            this.child(busy_indicator(
                "resource-source-line-busy",
                crate::routes::library::source_presenters::CHECKING,
                gpui_component::spinner::Spinner::new().xsmall(),
            ))
        })
        .child(
            div()
                .min_w_0()
                .truncate()
                .when(line.flagged, |this| {
                    this.font_medium().text_color(cx.theme().warning)
                })
                .child(line.text),
        )
        .when_some(line.action, |this, action| {
            if action == SourceAction::AddNewMembers {
                return this.children(
                    [Some(action), line.secondary]
                        .into_iter()
                        .flatten()
                        .enumerate()
                        .map(|(index, action)| {
                            let view = view.clone();
                            let button = if index == 0 {
                                desktop_ui::primitives::button::button(
                                    ("resource-source-line-new", index),
                                    desktop_ui::primitives::button::ButtonRole::Primary,
                                )
                            } else {
                                app_button(("resource-source-line-new", index), ButtonRole::Neutral)
                            };
                            button
                                .label(action.label())
                                .accessibility_label(
                                    crate::routes::library::source_presenters::new_members_action_label(
                                        action, &status,
                                    ),
                                )
                                .xsmall()
                                .disabled(answering)
                                .on_click(move |_, _, cx| {
                                    let event = if action == SourceAction::AddNewMembers {
                                        ResourceDetailEvent::AddNewMembers
                                    } else {
                                        ResourceDetailEvent::SkipNewMembers
                                    };
                                    let _ = view.update(cx, |_, cx| cx.emit(event));
                                })
                        }),
                );
            }
            let button = if action == SourceAction::Update {
                desktop_ui::primitives::button::button(
                    "resource-source-line-action",
                    desktop_ui::primitives::button::ButtonRole::Primary,
                )
            } else {
                app_button("resource-source-line-action", ButtonRole::Neutral)
            };
            this.child(
                button
                    .label(if opening {
                        crate::routes::library::source_presenters::OPENING_MARKETPLACE
                    } else {
                        action.label()
                    })
                    .xsmall()
                    .loading(opening)
                    .on_click(move |_, _, cx| {
                        let event = match action {
                            SourceAction::Update => ResourceDetailEvent::UpdateSource,
                            SourceAction::TryAgain => ResourceDetailEvent::CheckForUpdates,
                            SourceAction::ChangeSourceFolder => {
                                ResourceDetailEvent::ChangeSourceFolder
                            }
                            SourceAction::OpenMarketplace => ResourceDetailEvent::OpenMarketplace,
                            SourceAction::AddNewMembers => ResourceDetailEvent::AddNewMembers,
                            SourceAction::SkipNewMembers => ResourceDetailEvent::SkipNewMembers,
                        };
                        let _ = view.update(cx, |_, cx| cx.emit(event));
                    }),
            )
        })
        .when_some(see_changes, |this, see| {
            this.child(see_changes_button(
                "resource-source-line-see-changes",
                see,
                see_view,
                cx,
            ))
        })
        .children(with_separators(plugins, true));
    // It shrinks with its cell, so a long source name truncates rather than overflowing.
    v_flex()
        .min_w_0()
        .gap_1()
        .child(row)
        .when_some(failure, |this, failure| {
            this.child(
                div()
                    .id("resource-source-line-failed")
                    .test_support()
                    .role(Role::Status)
                    .aria_label(failure)
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(failure),
            )
        })
        .when_some(note, |this, note| {
            this.child(
                div()
                    .id("resource-source-line-note")
                    .test_support()
                    .role(Role::Status)
                    .aria_label(note)
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(note),
            )
        })
}

/// The Permissions row, "Asks before running · Allow": the Resource was installed with its
/// permissions declined; it works, and the harness asks before each tool. Allow, a quiet
/// button like the Versions row's, delivers them.
fn permissions_row(
    labels: Pixels,
    view: WeakEntity<ResourceDetailView>,
    cx: &App,
) -> impl IntoElement {
    fact_row(
        "resource-permissions-fact-value",
        PERMISSIONS,
        labels,
        h_flex()
            .id("resource-declined-permissions")
            .test_support()
            .role(Role::Status)
            .aria_label(ASKS_BEFORE_RUNNING)
            .min_w_0()
            .items_center()
            .gap_1()
            .child(div().min_w_0().truncate().child(ASKS_BEFORE_RUNNING))
            .child(
                quiet_button("resource-declined-permissions-allow", cx)
                    .label(ALLOW_PERMISSIONS)
                    .accessibility_label(ALLOW_PERMISSIONS_LABEL)
                    .xsmall()
                    .on_click(emit_on_click(view, ResourceDetailEvent::AllowPermissions)),
            ),
    )
}

/// The Permissions row's label, its value, its button, and the button's accessible name.
const PERMISSIONS: &str = "Permissions";
pub(crate) const ASKS_BEFORE_RUNNING: &str = "Asks before running";
const ALLOW_PERMISSIONS: &str = "Allow";
pub(crate) const ALLOW_PERMISSIONS_LABEL: &str = "Allow its tool permissions";

/// "Not sent to Cursor · Send": a Target deselected at install, and the way back.
fn excluded_line(
    index: usize,
    label: &str,
    view: WeakEntity<ResourceDetailView>,
) -> impl IntoElement {
    let text = format!("Not sent to {}", domain::trust::visible_text(label));
    h_flex()
        .id(("resource-excluded-target", index))
        .role(Role::Group)
        .aria_label(text.clone())
        .items_center()
        .gap_2()
        .child(div().child(text))
        .child(
            app_button(
                ("resource-excluded-target-send", index),
                ButtonRole::Neutral,
            )
            .label("Send")
            .xsmall()
            .on_click(move |_, _, cx| {
                let _ = view.update(cx, |_, cx| {
                    cx.emit(ResourceDetailEvent::IncludeTarget(index));
                });
            }),
        )
}

/// "Claude Code already has a CLAUDE.md · Replace · Keep": the harness's global instruction
/// file holds content Kitling did not write for this Instruction, so nothing was written there.
/// Replace writes it (the previous content stays in the Library); Keep stops sending it there.
fn taken_file_line(
    index: usize,
    text: SharedString,
    view: &WeakEntity<ResourceDetailView>,
) -> impl IntoElement {
    let choice = |id: &'static str, label: &'static str, event: ResourceDetailEvent| {
        let view = view.clone();
        app_button((id, index), ButtonRole::Neutral)
            .label(label)
            .xsmall()
            .on_click(move |_, _, cx| {
                let _ = view.update(cx, |_, cx| cx.emit(event.clone()));
            })
    };
    h_flex()
        .id(("resource-taken-file", index))
        .test_support()
        .role(Role::Group)
        .aria_label(text.clone())
        .items_center()
        .gap_2()
        .child(div().min_w_0().truncate().child(text))
        .child(choice(
            "resource-taken-file-replace",
            "Replace",
            ResourceDetailEvent::TakenFile(index, TakenFileChoice::Replace),
        ))
        .child(choice(
            "resource-taken-file-keep",
            "Keep",
            ResourceDetailEvent::TakenFile(index, TakenFileChoice::Keep),
        ))
}

/// The user's own copies as the details show them.
#[derive(Clone, Default)]
pub(super) struct TakenCopies {
    /// One line each, in the detail's order, so a line's position names its copy.
    pub(super) lines: Arc<[TakenCopyLine]>,
    /// The banner over the user's own copies, and which lines its Details lists.
    pub(super) own: Option<OwnCopies>,
    /// The Targets the lines name, whose copies the attention count leaves out.
    pub(super) targets: Arc<[String]>,
}

/// "Claude Code has its own copy", and why Kitling could not update it when it tried.
#[derive(Clone)]
pub(super) struct TakenCopyLine {
    pub(super) text: SharedString,
    pub(super) reason: Option<SharedString>,
    /// "Use Cursor's version", where the Library can make the copy its version.
    pub(super) use_copy: Option<SharedString>,
    /// Another Resource's copy holds the place: the line offers Open (that Resource) in place
    /// of Use Kitling's version.
    pub(super) held_by_other: bool,
    /// The question an edit made in a harness folder asks (L6 states), in place of the own
    /// copy choices.
    pub(super) ask: Option<CopyAsk>,
}

/// "Cursor has its own copy · Use Cursor's version · Use Kitling's version · Keep theirs":
/// automatic delivery leaves the user's own copy alone. Use Cursor's version makes their copy
/// the Library's version (offered where the Library can read it); Use Kitling's version keeps
/// their copy as a version and writes the Library's over it; Keep theirs stops sending the
/// Resource there. A copy Kitling could not update shows why on hover. Where another
/// Resource's copy holds the place ("Claude Code: the skill “fix-lint” already uses this
/// name"), Open shows that Resource instead. `shown` replaces the visible words (not the
/// accessible name) under the own copies banner, whose summary already says the rest.
fn taken_copy_line(
    index: usize,
    line: &TakenCopyLine,
    shown: Option<SharedString>,
    view: &WeakEntity<ResourceDetailView>,
    cx: &App,
) -> AnyElement {
    if let Some(ask) = &line.ask {
        return edit_ask_line(index, line, ask, view, cx);
    }
    let choice = |id: &'static str, label: SharedString, event: ResourceDetailEvent| {
        let view = view.clone();
        app_button((id, index), ButtonRole::Neutral)
            .label(label)
            .xsmall()
            .on_click(move |_, _, cx| {
                let _ = view.update(cx, |_, cx| cx.emit(event.clone()));
            })
    };
    // Under the banner the words are a harness's name: a column as wide as the facts' labels
    // lines the choices up.
    let text = div()
        .min_w_0()
        .when(shown.is_some(), |this| this.min_w(px(FACT_LABEL_WIDTH)))
        .truncate()
        .child(shown.unwrap_or_else(|| line.text.clone()));
    h_flex()
        .id(("resource-taken-copy", index))
        .test_support()
        .role(Role::Group)
        .aria_label(line.text.clone())
        .items_center()
        .gap_2()
        .map(|this| match line.reason.clone() {
            Some(reason) => this.child(
                text.id(("resource-taken-copy-reason", index))
                    .tooltip(move |window, cx| Tooltip::new(reason.clone()).build(window, cx)),
            ),
            None => this.child(text),
        })
        .when_some(line.use_copy.clone(), |this, label| {
            this.child(choice(
                "resource-taken-copy-use-copy",
                label,
                ResourceDetailEvent::TakenCopy(index, TakenFileChoice::UseCopy),
            ))
        })
        .map(|this| {
            if line.held_by_other {
                this.child(choice(
                    "resource-taken-copy-open",
                    OPEN_OTHER_RESOURCE.into(),
                    ResourceDetailEvent::OpenTakenCopyHolder(index),
                ))
            } else {
                this.child(choice(
                    "resource-taken-copy-use",
                    USE_KITLINGS_VERSION.into(),
                    ResourceDetailEvent::TakenCopy(index, TakenFileChoice::Replace),
                ))
            }
        })
        .child(choice(
            "resource-taken-copy-keep",
            KEEP_THEIRS.into(),
            ResourceDetailEvent::TakenCopy(index, TakenFileChoice::Keep),
        ))
        .into_any_element()
}

/// "Claude Code's copy was changed. Agents can't change your Library, so Kitling asks first.",
/// after a warning icon, then Show in Finder and the case's buttons (L6 states): Keep
/// <Harness>'s, Keep this edit, Use update, Use Kitling's version, Review project. A line whose
/// question another line already asks draws nothing.
fn edit_ask_line(
    index: usize,
    line: &TakenCopyLine,
    ask: &CopyAsk,
    view: &WeakEntity<ResourceDetailView>,
    cx: &App,
) -> AnyElement {
    if ask.hidden {
        return div().into_any_element();
    }
    let buttons = ask.actions.iter().map(|(label, action)| {
        let (id, event) = match action {
            CopyAskAction::UseCopy(line) => (
                ("resource-taken-copy-use-copy", *line),
                ResourceDetailEvent::TakenCopy(*line, TakenFileChoice::UseCopy),
            ),
            CopyAskAction::Replace => (
                ("resource-taken-copy-use", index),
                ResourceDetailEvent::TakenCopy(index, TakenFileChoice::Replace),
            ),
            CopyAskAction::ReviewProject => (
                ("resource-taken-copy-review-project", index),
                ResourceDetailEvent::ReviewTakenCopyProject(index),
            ),
        };
        app_button(id, ButtonRole::Neutral)
            .label(SharedString::from(label.clone()))
            .xsmall()
            .on_click(emit_on_click(view.clone(), event))
    });
    let show_in_finder = ask.show_in_finder.then(|| {
        icon_button(
            ("resource-taken-copy-show", index),
            SHOW_COPY_IN_FINDER,
            Icon::new(IconName::FolderOpen),
            cx,
        )
        .xsmall()
        .on_click(emit_on_click(
            view.clone(),
            ResourceDetailEvent::ShowTakenCopy(index),
        ))
    });
    v_flex()
        .id(("resource-taken-copy", index))
        .test_support()
        .role(Role::Group)
        .aria_label(line.text.clone())
        .gap_1()
        .child(
            h_flex()
                .items_start()
                .gap_2()
                .child(
                    Icon::new(IconName::TriangleAlert)
                        .size_3()
                        .flex_none()
                        .mt(px(3.))
                        .text_color(cx.theme().warning),
                )
                .child(div().min_w_0().child(line.text.clone())),
        )
        .child(
            h_flex()
                .items_center()
                .gap_2()
                .children(show_in_finder)
                .children(buttons),
        )
        .into_any_element()
}

/// The Details toggle's words; the chevron after them says whether it is open.
const OWN_COPIES_DETAILS: &str = "Details";

/// The user's own copies in one calm banner: "3 harnesses already have their own copy (Codex,
/// Cursor, Pi)", then Use Kitling's version and Keep theirs for all of them, and a
/// closed Details › that lists each copy's own line with its own choices.
fn own_copies_banner(
    own: &OwnCopies,
    lines: &[TakenCopyLine],
    open: bool,
    view: &WeakEntity<ResourceDetailView>,
    inspector: &Entity<ResourceInspectorView>,
    cx: &App,
) -> AnyElement {
    let summary = SharedString::from(own.summary.clone());
    let bulk = |id: &'static str, label: &'static str, spoken: &str, choice| {
        app_button(id, ButtonRole::Neutral)
            .label(label)
            .accessibility_label(SharedString::from(spoken.to_owned()))
            .xsmall()
            .on_click(emit_on_click(
                view.clone(),
                ResourceDetailEvent::AllOwnCopies(choice),
            ))
    };
    let toggle = inspector.downgrade();
    let details = quiet_button("resource-own-copies-details", cx)
        .label(OWN_COPIES_DETAILS)
        .child(
            Icon::new(if open {
                IconName::ChevronDown
            } else {
                IconName::ChevronRight
            })
            .xsmall(),
        )
        .xsmall()
        .aria_expanded(open)
        .on_click(move |_, _, cx| {
            let _ = toggle.update(cx, ResourceInspectorView::toggle_own_copies);
        });
    v_flex()
        .id("resource-own-copies")
        .test_support()
        .role(Role::Group)
        .aria_label(summary.clone())
        .w_full()
        .gap_1p5()
        .px_3()
        .py_2()
        .rounded_lg()
        .bg(cx.theme().secondary)
        .child(
            div()
                .id("resource-own-copies-summary")
                .test_support()
                .role(Role::Label)
                .aria_label(summary.clone())
                .text_color(cx.theme().foreground)
                .child(summary),
        )
        .child(
            Collapsible::new()
                .open(open)
                .gap(px(6.))
                .child(
                    h_flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(bulk(
                            "resource-own-copies-use",
                            USE_KITLINGS_VERSION,
                            &own.use_kitlings_label,
                            TakenFileChoice::Replace,
                        ))
                        .child(bulk(
                            "resource-own-copies-keep",
                            KEEP_THEIRS,
                            &own.keep_theirs_label,
                            TakenFileChoice::Keep,
                        ))
                        .child(details),
                )
                .content(v_flex().id("resource-own-copies-lines").gap_1p5().children(
                    own.lines.iter().filter_map(|(index, shown)| {
                        lines.get(*index).map(|line| {
                            taken_copy_line(
                                *index,
                                line,
                                Some(SharedString::from(shown.clone())),
                                view,
                                cx,
                            )
                        })
                    }),
                )),
        )
        .into_any_element()
}

/// "Codex is using AGENTS.override.md instead": the Harness reads its override file, not the
/// instruction file this Instruction is delivered to. No actions: Kitling never touches it.
fn override_file_line(index: usize, text: SharedString) -> impl IntoElement {
    div()
        .id(("resource-instruction-override", index))
        .test_support()
        .role(Role::Status)
        .aria_label(text.clone())
        .min_w_0()
        .truncate()
        .child(text)
}

/// "Claude Code plugin ⓘ · Remove copy" in the Source row (S4b): the harness loads the
/// Resource from its own plugin, so Kitling delivers nothing there. The reason is the ⓘ
/// tooltip, which keyboard users reach by focusing it. What follows replaces itself in place:
/// Remove copy (asks first), busy while it runs, then "Copy removed", or why nothing was
/// removed with Try again; an edited copy only says so, and offers no removal: its taken copy
/// line offers the choices.
fn plugin_line(
    index: usize,
    line: PluginLine,
    view: WeakEntity<ResourceDetailView>,
    inspector: &Entity<ResourceInspectorView>,
    cx: &App,
) -> impl IntoElement {
    let PluginLine {
        text,
        reason,
        state,
        acted_on,
        ..
    } = line;
    let reason: SharedString = reason.into();
    let ring = cx.theme().ring;
    let remove = move |label: &'static str| {
        let view = view.clone();
        app_button(
            ("resource-plugin-provided-remove", index),
            ButtonRole::Neutral,
        )
        .label(label)
        .xsmall()
        .on_click(move |_, _, cx| {
            let _ = view.update(cx, |_, cx| {
                cx.emit(ResourceDetailEvent::RemovePluginCopy(index));
            });
        })
    };
    let reason_mark = div()
        .id(("resource-plugin-provided-reason", index))
        .test_support()
        .role(Role::Image)
        .aria_label(reason.clone())
        .rounded_sm()
        .border_1()
        .border_color(gpui::transparent_black())
        .focus_visible(move |style| style.border_color(ring))
        .tooltip(move |window, cx| Tooltip::new(reason.clone()).build(window, cx))
        .child(
            Icon::new(IconName::Info)
                .xsmall()
                .text_color(cx.theme().muted_foreground),
        );
    // The line a Remove copy started from keeps the focus its action had once it is gone.
    let reason_mark = if acted_on {
        reason_mark.track_focus(inspector.read(cx).plugin_reason_focus())
    } else {
        reason_mark.focusable().tab_stop(true)
    };
    h_flex()
        .id(("resource-plugin-provided", index))
        .test_support()
        .role(Role::Group)
        .aria_label(SharedString::from(text.clone()))
        .items_center()
        .gap_2()
        .child(
            h_flex()
                .min_w_0()
                .items_center()
                .gap_1()
                .child(div().min_w_0().truncate().child(text))
                .child(reason_mark),
        )
        .map(|this| match state {
            PluginLineState::Settled => this,
            PluginLineState::Removable => this.child(remove(REMOVE_COPY)),
            // The icon slot is where a loading button shows its spinner.
            PluginLineState::Removing => this.child(
                remove(REMOVING_COPY)
                    .icon(IconName::LoaderCircle)
                    .loading(true),
            ),
            PluginLineState::Removed => this.child(status_line(
                ("resource-plugin-provided-status", index),
                COPY_REMOVED,
                Tone::Neutral,
                IconName::Check,
                cx,
            )),
            PluginLineState::Edited => this.child(status_line(
                ("resource-plugin-provided-status", index),
                COPY_EDITED,
                Tone::Warning,
                IconName::TriangleAlert,
                cx,
            )),
            PluginLineState::Failed { text, retry } => this
                .child(status_line(
                    ("resource-plugin-provided-status", index),
                    text,
                    Tone::Warning,
                    IconName::TriangleAlert,
                    cx,
                ))
                .when(retry, |this| this.child(remove("Try again"))),
        })
}

/// The one delivery exception: "Not in Codex yet" in words, or an outside change with View
/// change, which opens the version history. An outside change is information, not a warning,
/// so it reads muted with View change as its button; accent stays reserved for selection.
fn exception_line(
    exception: &DeliveryException,
    view: WeakEntity<ResourceDetailView>,
    cx: &App,
) -> impl IntoElement {
    let (text, action) = delivery_exception_copy(exception);
    let changed_outside = matches!(exception, DeliveryException::ChangedOutside { .. });
    h_flex()
        .id("resource-delivery-exception")
        .test_support()
        .role(Role::Status)
        .aria_label(text.clone())
        .items_center()
        .gap_2()
        .child(
            div()
                .when(!changed_outside, |this| {
                    this.font_medium().text_color(cx.theme().warning)
                })
                .child(text),
        )
        .when_some(action, |this, action| {
            this.child(
                app_button("resource-delivery-exception-action", ButtonRole::Neutral)
                    .label(action)
                    .xsmall()
                    .on_click(move |_, _, cx| {
                        let _ = view.update(cx, |_, cx| {
                            cx.emit(ResourceDetailEvent::ViewChange);
                        });
                    }),
            )
        })
}

/// The harness mark size in the facts strip, and the gap between marks.
const LOCATION_TOOL_ICON_SIZE: f32 = 16.;
const LOCATION_TOOL_ICON_GAP: f32 = 4.;

/// The expanded list of files the Resource is installed at.
#[derive(IntoElement)]
struct Locations {
    locations: Vec<ResourceLocation>,
    is_dark: bool,
}

impl RenderOnce for Locations {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        // The place is in the list caption when every copy shares it.
        let show_place = self
            .locations
            .split_first()
            .is_some_and(|(first, rest)| rest.iter().any(|location| location.place != first.place));
        let tool_column_width = location_tool_column_width(&self.locations);
        v_flex()
            .id("resource-locations")
            .test_support()
            .role(Role::List)
            .aria_label("Locations")
            .gap_1()
            .children(self.locations.iter().enumerate().map(|(index, location)| {
                render_resource_location(
                    index,
                    location,
                    LocationColumns {
                        show_place,
                        tool_column_width,
                        is_dark: self.is_dark,
                    },
                    cx,
                )
            }))
    }
}

/// The width of the leading tool column: room for the most marks any one location has, so
/// every path starts at the same x.
fn location_tool_column_width(locations: &[ResourceLocation]) -> Pixels {
    let marks = locations
        .iter()
        .map(|location| location.harnesses.len())
        .max()
        .unwrap_or(1)
        .max(1);
    #[allow(clippy::cast_precision_loss)] // A handful of harnesses.
    let marks = marks as f32;
    px(marks.mul_add(
        LOCATION_TOOL_ICON_SIZE + LOCATION_TOOL_ICON_GAP,
        -LOCATION_TOOL_ICON_GAP,
    ))
}

/// What every location row shares, so the rows line up.
#[derive(Clone, Copy)]
struct LocationColumns {
    /// Copies differ in place, so each row names its own.
    show_place: bool,
    tool_column_width: Pixels,
    is_dark: bool,
}

/// One file the Resource is installed at: the marks of the tools that read it in a leading
/// column, then the path at its own width with its place (when copies differ in place), any
/// status, and a built-in mark beside it.
fn render_resource_location(
    index: usize,
    location: &ResourceLocation,
    columns: LocationColumns,
    cx: &App,
) -> gpui::AnyElement {
    let path: SharedString = location.path.clone().into();
    let tools = location
        .harnesses
        .iter()
        .map(|harness| runtime::harness_catalog::display_name(*harness))
        .collect::<Vec<_>>()
        .join(", ");
    let built_in_owner = location
        .harnesses
        .first()
        .map_or("its AI harness", |harness| {
            runtime::harness_catalog::display_name(*harness)
        });
    h_flex()
        .id(("resource-location", index))
        .role(Role::ListItem)
        .aria_label(format!(
            "{}, {}{}{}, read by {tools}",
            location.path,
            location.place,
            location
                .status
                .map_or_default(|status| format!(", {status}")),
            if location.built_in { ", built-in" } else { "" },
        ))
        .w_full()
        .min_w_0()
        .gap_2()
        .child(
            h_flex()
                .flex_none()
                .w(columns.tool_column_width)
                .gap(px(LOCATION_TOOL_ICON_GAP))
                .children(
                    location
                        .harnesses
                        .iter()
                        .enumerate()
                        .map(|(tool_index, harness)| {
                            let name: SharedString =
                                runtime::harness_catalog::display_name(*harness).into();
                            div()
                                .id(SharedString::from(format!(
                                    "resource-location-{index}-tool-{tool_index}"
                                )))
                                .tooltip(move |window, cx| {
                                    Tooltip::new(name.clone()).build(window, cx)
                                })
                                .child(harness_icon(*harness, columns.is_dark))
                        }),
                ),
        )
        .child(
            div()
                .id(("resource-location-path", index))
                .min_w_0()
                .truncate()
                .font_family(cx.theme().mono_font_family.clone())
                .tooltip(move |window, cx| Tooltip::new(path.clone()).build(window, cx))
                .child(location.path.clone()),
        )
        // A long place ("… · reads Codex's folder") shrinks with the path rather than
        // squeezing the path out of the row.
        .when(columns.show_place, |this| {
            let place: SharedString = location.place.clone().into();
            this.child(
                div()
                    .id(("resource-location-place", index))
                    .min_w_0()
                    .truncate()
                    .tooltip(move |window, cx| Tooltip::new(place.clone()).build(window, cx))
                    .child(location.place.clone()),
            )
        })
        .when_some(location.status, |this, status| {
            this.child(
                div()
                    .flex_none()
                    .font_medium()
                    .text_color(cx.theme().warning)
                    .child(status),
            )
        })
        .when(location.built_in, |this| {
            let tooltip: SharedString =
                format!("Shipped and managed by {built_in_owner}; edits may be replaced").into();
            this.child(
                div()
                    .id(("resource-location-built-in", index))
                    .flex_none()
                    .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
                    .child("Built-in"),
            )
        })
        .into_any_element()
}
