//! The detail pane's facts: one metadata bar of chips (the harnesses that have the Resource,
//! what to type, its version, source and tags), then a row for each exception the bar does not
//! show (Off, permissions, a source that needs the user, a plugin copy to remove, decisions
//! waiting, the user's own copies, any other copy that needs attention). The banners below them
//! live here too.

use super::description::{ResourceDescriptionSnapshot, render_resource_description};
use super::{Banner, ResourceDetailEvent, ResourceDetailView, banner_action, emit_on_click};
use crate::features::document_canvas::{warning_strip, warning_words};
use crate::features::harness_icons;
use crate::features::menu::view_item;
use crate::features::{harness_stack::HarnessAvatarStack, resource_components::kind_label};
use crate::presenters::{CHOOSE_HARNESSES, FINISH_SETUP};
use crate::routes::discover::sources::source_presenters::{SourceAction, SourceLine};
use crate::routes::library::library_collection_view::tag_popover::{
    TagAddHandler, TagToggleHandler, render_tag_picker_body,
};
use crate::routes::library::request_presenters::REVIEW;
use crate::routes::library::tag_presenters::{ADD_TAG_LABEL, ADD_TAG_PROMPT, TAGS};
use crate::routes::paged_query_collection::TRY_AGAIN;
use crate::routes::resources::resource_inspector::ResourceInspectorView;
use crate::routes::resources::resource_presenters::{
    COPY_EDITED, COPY_REMOVED, DeliveryException, FollowBanner, InstallationFact, KEEP_MINE,
    KEEP_THEIRS, MOVE_TO_TRASH, OFF, OPEN_OTHER_RESOURCE, PLUGIN_UNINSTALLED, PermissionsFact,
    PluginLine, PluginLineState, PluginUninstallState, REMOVE_COPY, REMOVE_LINK, REMOVING_COPY,
    REPLACE_LINK, REVIEW_PROJECT, SHOW_COPY_IN_FINDER, TURN_ON, TakenCopyKind, TakenFileChoice,
    UNINSTALL_PLUGIN, UNINSTALLING_PLUGIN, USE_UPDATE, attention_locations, attention_text,
    built_in_locations, built_in_text, delivery_exception_copy, plugin_uninstall_failed,
};
use crate::routes::resources::run_with::{NOT_DELIVERED, RunWith};
use crate::routes::resources::version_picker::{
    LOADING_VERSIONS, PickerList, SHOW_FULL_HISTORY, VERSIONS_LOAD_FAILED, VersionPicker,
    VersionPickerFact, trigger_accessible_name,
};
use desktop_app::setup_stage::{SetupStage, SetupStageModel};
use desktop_ui::primitives::button::{
    ButtonRole, CHIP_HEIGHT, CHIP_PADDING, button as app_button, chip_button, icon_button,
    quiet_button, quiet_chip_button, quiet_open_button,
};
use desktop_ui::primitives::copy::COPIED;
use desktop_ui::primitives::feedback::busy_indicator;
use desktop_ui::primitives::notice::Notice;
use desktop_ui::primitives::status::{Tone, announce, badge as status_badge, status_line};
use domain::{harness::HarnessId, resource::ResourceKind};
use gpui::{AnyElement, App, Entity, Role, SharedString, WeakEntity, Window, div, prelude::*, px};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, StyledExt as _, h_flex,
    input::InputState,
    menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
    popover::Popover,
    tooltip::Tooltip,
    v_flex,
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

/// A Target the Resource is not delivered to, and the label of the action that delivers it again.
#[derive(Clone)]
pub(super) struct ExcludedTarget {
    pub(super) text: SharedString,
    pub(super) include: &'static str,
}

/// The Resource's metadata bar, its description, then the rows for its exceptions.
#[derive(Clone, IntoElement)]
pub(super) struct FactsStrip {
    pub(super) description: ResourceDescriptionSnapshot,
    /// The Resource's kind (`Skill`, `Agent`, `Command`, `Instruction`).
    pub(super) kind: ResourceKind,
    /// Whether the bar starts with the kind: only where kinds mix.
    pub(super) show_type: bool,
    /// The AI harnesses the Resource is currently available in, in display order.
    pub(super) harnesses: Arc<[HarnessId]>,
    /// What to type to run it in each harness that has it. `None` for Instructions, which
    /// nothing runs by name.
    pub(super) run_with: Option<Arc<RunWith>>,
    /// With two or more versions: the picker naming the version in use. With one the bar says
    /// nothing; More actions opens Version history.
    pub(super) version_picker: Option<VersionPickerFact>,
    /// The Resource's tags: plain pills, then Add tag.
    pub(super) tags: Arc<[String]>,
    /// State for the inline tag picker popover alongside the tag chips.
    pub(super) tag_picker: DetailTagPicker,
    /// The marketplaces the Skill was added to, one row each.
    pub(super) publications: Vec<PublicationRow>,
    pub(super) facts: Arc<[InstallationFact]>,
    /// The source the Resource follows, as one status line.
    pub(super) source_line: Option<SourceLine>,
    /// It was installed without the tool permissions it asks for: a row says so.
    pub(super) permissions: Option<PermissionsFact>,
    /// Unapproved permissions cannot be read or left out, so nothing is sent until approved.
    pub(super) permissions_unreadable: bool,
    /// The Resource is off: its line leads, and the delivery lines below it go, since no
    /// harness gets it.
    pub(super) off_line: Option<OffLine>,
    /// Labels of the Targets deselected at install.
    pub(super) excluded_targets: Arc<[ExcludedTarget]>,
    /// Targets an enabled harness plugin provides: a line each only when it has something
    /// to say beyond "From plugin …" (a copy to remove, or what became of one).
    pub(super) plugin_lines: Vec<PluginLine>,
    /// "Claude Code already has a CLAUDE.md": Targets whose instruction file is taken.
    pub(super) taken_files: Arc<[SharedString]>,
    /// "Claude Code has its own copy": the user's own copies automatic delivery leaves alone.
    pub(super) taken_copies: TakenCopies,
    /// "Codex is using AGENTS.override.md instead": Targets whose Harness reads an override.
    pub(super) delivery_notes: Arc<[SharedString]>,
    /// A Harness did not get the current version as it is.
    pub(super) exception: Option<DeliveryException>,
    /// Opens the version history on an outside change.
    pub(super) view: WeakEntity<ResourceDetailView>,
    /// The Library's line beside the details already says no AI harness gets anything.
    pub(super) library_says_no_harness: bool,
    /// Owns which command was just copied.
    pub(super) inspector: Entity<ResourceInspectorView>,
}

impl RenderOnce for FactsStrip {
    #[allow(clippy::too_many_lines)]
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            description,
            kind,
            show_type,
            harnesses,
            run_with,
            version_picker,
            tags,
            tag_picker,
            publications,
            facts,
            source_line,
            permissions,
            permissions_unreadable,
            off_line,
            excluded_targets,
            plugin_lines,
            taken_files,
            taken_copies,
            delivery_notes,
            exception,
            view,
            library_says_no_harness,
            inspector,
        } = self;
        // Off, no harness gets the Resource on purpose: its line says where a copy stays, and
        // nothing about delivery waits for the user.
        let on = off_line.is_none();
        // An edited copy is named on its taken copy line, and the exception line names its own
        // copies: these lines are for the rest.
        let attention = attention_locations(&facts, &taken_copies.targets, exception.as_ref());
        let built_in = built_in_locations(&facts);
        // A harness that loads the Resource from a plugin has it. While no harness gets
        // the Library at all, the Library's own line says so once, not every Resource. When
        // delivery is held by unreadable permissions, the Permissions row or request banner
        // already explains why it is not sent.
        let has_delivery_exception = !excluded_targets.is_empty()
            || !taken_files.is_empty()
            || !taken_copies.lines.is_empty()
            || !delivery_notes.is_empty()
            || exception.is_some();
        let installed_nowhere = harnesses.is_empty()
            && facts.is_empty()
            && plugin_lines.is_empty()
            && !library_says_no_harness
            && !permissions_unreadable
            && !has_delivery_exception;
        let permissions_state = on.then_some(permissions).flatten();
        // A source that needs nothing from the user is one more chip; otherwise a row of its own.
        let (source_chip, source_row) = match source_line {
            Some(line) if needs_user(&line) => (None, Some(line)),
            line => (line, None),
        };
        // A Target the user deselected offers its own Send below; otherwise no harness is
        // enabled, and enabling one is the way on.
        let set_up = (installed_nowhere && excluded_targets.is_empty())
            .then(|| set_up_action(SetupStageModel::get(cx).read(cx).stage()));
        let bar = MetadataBar {
            kind: show_type.then_some(kind),
            harnesses: on.then_some(harnesses),
            run_with,
            set_up,
            facts: Arc::clone(&facts),
            not_synced: Arc::clone(&taken_copies.harnesses),
            version_picker,
            source: source_chip,
            tags,
            tag_picker,
            view: view.clone(),
            inspector: inspector.clone(),
        };

        v_flex()
            .id("resource-facts")
            .debug_selector(|| "resource-facts".to_owned())
            .role(Role::Group)
            .aria_label("Details")
            .w_full()
            .gap_3()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(bar.render(cx))
            .child(
                // The description sets its own type; the rows' small muted type isn't for its field.
                div()
                    .w_full()
                    .text_base()
                    .text_color(cx.theme().foreground)
                    .child(render_resource_description(description, cx)),
            )
            .when_some(off_line, |this, line| {
                this.child(off_line_row(line, view.clone(), cx))
            })
            .when_some(source_row, |this, line| {
                this.child(source_status_line(line, view.clone(), cx))
            })
            .when_some(permissions_state, |this, state| {
                this.child(permissions_row(state, view.clone(), cx))
            })
            .children(
                publications
                    .into_iter()
                    .enumerate()
                    .map(|(index, row)| publication_row(index, row, &view, cx)),
            )
            // A harness that loads it from its own plugin still does when it is Off: the line
            // says so, with Uninstall plugin where the harness's own command can remove it.
            .children(
                plugin_lines
                    .into_iter()
                    .enumerate()
                    .filter(|(_, line)| {
                        line.state != PluginLineState::Settled
                            || line.uninstall.is_some()
                            || line.maybe
                    })
                    .map(|(index, line)| plugin_line(index, line, view.clone(), &inspector, cx)),
            )
            .when(on, |this| {
                this.children(
                    excluded_targets
                        .iter()
                        .enumerate()
                        .map(|(index, target)| excluded_line(index, target.clone(), view.clone())),
                )
                .children(
                    taken_files
                        .iter()
                        .enumerate()
                        .map(|(index, text)| taken_file_line(index, text.clone(), &view)),
                )
                .children(
                    taken_copies
                        .lines
                        .iter()
                        .enumerate()
                        .map(|(index, line)| taken_copy_line(index, line, &view, cx)),
                )
                .children(
                    delivery_notes
                        .iter()
                        .enumerate()
                        .map(|(index, text)| delivery_note(index, text.clone())),
                )
                .when_some(exception, |this, exception| {
                    this.child(exception_line(&exception, view, cx))
                })
                .when(!attention.is_empty(), |this| {
                    this.child(
                        warning_strip(v_flex(), cx)
                            .id("resource-attention")
                            .test_support()
                            .role(Role::Group)
                            .aria_label("Needs attention")
                            .children(attention.iter().enumerate().map(|(index, location)| {
                                status_line(
                                    ("resource-attention-copy", index),
                                    attention_text(location),
                                    Tone::Warning,
                                    IconName::TriangleAlert,
                                    cx,
                                )
                            })),
                    )
                })
            })
            .children(built_in.iter().enumerate().map(|(index, location)| {
                let text: SharedString = built_in_text(location).into();
                div()
                    .id(("resource-built-in", index))
                    .test_support()
                    .role(Role::Status)
                    .aria_label(text.clone())
                    .min_w_0()
                    .child(text)
            }))
    }
}

/// The one row of chips under the title, wrapping when the pane is narrow.
struct MetadataBar {
    /// Shown only where kinds mix.
    kind: Option<ResourceKind>,
    /// The harnesses that have it; `None` while it is Off, when none does on purpose.
    harnesses: Option<Arc<[HarnessId]>>,
    run_with: Option<Arc<RunWith>>,
    /// Delivered nowhere, the way on, when the details own it.
    set_up: Option<(&'static str, ResourceDetailEvent)>,
    facts: Arc<[InstallationFact]>,
    /// The harnesses that keep a copy of their own; the rows below say why.
    not_synced: Arc<[HarnessId]>,
    version_picker: Option<VersionPickerFact>,
    source: Option<SourceLine>,
    tags: Arc<[String]>,
    tag_picker: DetailTagPicker,
    view: WeakEntity<ResourceDetailView>,
    inspector: Entity<ResourceInspectorView>,
}

impl MetadataBar {
    fn render(self, cx: &App) -> AnyElement {
        let Self {
            kind,
            harnesses,
            run_with,
            set_up,
            facts,
            not_synced,
            version_picker,
            source,
            tags,
            tag_picker,
            view,
            inspector,
        } = self;
        let delivered = harnesses.as_ref().is_some_and(|harnesses| {
            !harnesses.is_empty() && run_with.as_ref().is_none_or(|run| !run.lines.is_empty())
        });
        // Whether the first thing in the bar is filled, so its own edge is what lines up.
        let starts_filled = kind.is_none()
            && match &harnesses {
                Some(_) => delivered || set_up.is_some(),
                None => version_picker.is_none() && source.is_none() && !tags.is_empty(),
            };
        let mut chips: Vec<AnyElement> = Vec::with_capacity(tags.len() + 6);
        chips.extend(kind.map(|kind| type_chip(kind).into_any_element()));
        match harnesses {
            Some(harnesses) if delivered => {
                let (turned_on, turned_off) = split_turned_off(
                    &harnesses,
                    &desktop_app::preference_writer::turned_on_harnesses(cx),
                );
                let rows = harness_rows(
                    &turned_on,
                    &turned_off,
                    run_with.as_deref(),
                    &facts,
                    &not_synced,
                );
                chips.push(
                    harnesses_chip(turned_on, rows, run_with, &view, inspector, cx)
                        .into_any_element(),
                );
            }
            Some(_) => chips.push(not_delivered_chip(set_up, &view, cx).into_any_element()),
            None => {}
        }
        chips.extend(
            version_picker.map(|picker| version_chip(picker, &view, cx).into_any_element()),
        );
        chips.extend(source.map(|line| {
            h_flex()
                .min_h(px(CHIP_HEIGHT))
                .min_w_0()
                .max_w_full()
                .px(px(CHIP_PADDING))
                .child(source_status_line(line, view.clone(), cx))
                .into_any_element()
        }));
        chips.extend(tags.iter().enumerate().map(|(index, tag)| {
            tag_label(index, domain::trust::visible_text(tag).into(), cx).into_any_element()
        }));
        chips.push(add_tag_control(&tags, tag_picker, &view, cx).into_any_element());
        h_flex()
            .id("resource-metadata")
            .debug_selector(|| "resource-metadata".to_owned())
            .flex_wrap()
            .items_center()
            .gap_1()
            .children(chips.into_iter().enumerate().map(|(index, chip)| {
                if index == 0 && !starts_filled {
                    // Its words start on the column's edge; a wrapped line keeps that edge too.
                    div()
                        .min_w_0()
                        .max_w_full()
                        .ml(px(-CHIP_PADDING))
                        .child(chip)
                        .into_any_element()
                } else {
                    chip
                }
            }))
            .into_any_element()
    }
}

/// The Off line as the details show it.
#[derive(Clone, Debug)]
pub(super) struct OffLine {
    /// "In your Library only", or "Cursor still has your own copy": said after the Off badge.
    pub(super) reason: SharedString,
    /// A change of this Resource is in flight, so Turn on waits.
    pub(super) busy: bool,
}

/// "[Off] In your Library only [Turn on]": the first row under an Off Resource's bar.
fn off_line_row(line: OffLine, view: WeakEntity<ResourceDetailView>, cx: &App) -> impl IntoElement {
    let label = SharedString::from(format!("{OFF}. {}", line.reason));
    h_flex()
        .id("resource-off")
        .test_support()
        .role(Role::Group)
        .aria_label(label)
        .flex_wrap()
        .items_center()
        .gap_2()
        .child(
            h_flex()
                .min_w_0()
                .items_center()
                .gap_2()
                .text_color(cx.theme().foreground)
                .child(status_badge("resource-off-badge", OFF, Tone::Neutral))
                .child(div().min_w_0().child(line.reason)),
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
    pub(super) line: crate::routes::resources::publish::publications::PublicationLine,
    /// Its action runs.
    pub(super) busy: bool,
    /// Its last action changed nothing, in words.
    pub(super) failure: Option<String>,
}

/// A Marketplace's state, "team-plugins: waiting for you to commit", or a state that needs the
/// user with its one action ("team-plugins has an older version" with Update it there). A
/// flagged state is said in words beside a warning mark, never by colour alone.
fn publication_row(
    index: usize,
    row: PublicationRow,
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
        .child(div().flex_none().child(MARKETPLACE_LABEL))
        .child(div().flex_1().min_w_0().child(value))
        .into_any_element()
}

/// What a Marketplace row starts with.
const MARKETPLACE_LABEL: &str = "Shared";

/// A Resource's kind, first in the bar where kinds mix.
fn type_chip(kind: ResourceKind) -> impl IntoElement {
    let label = kind_label(kind);
    div()
        .id("resource-type-fact")
        .test_support()
        .role(Role::Label)
        .aria_label(label)
        .px(px(CHIP_PADDING))
        .child(label)
}

/// A tag, as a soft filled pill. It only says the tag: Add tag changes the tags, and Filter
/// narrows the list by one.
fn tag_label(index: usize, tag: SharedString, cx: &App) -> impl IntoElement {
    div()
        .id(("resource-tag", index))
        .test_support()
        .role(Role::Label)
        .aria_label(tag.clone())
        .px_2()
        .py_0p5()
        .rounded_full()
        .bg(cx.theme().secondary)
        .text_xs()
        .text_color(cx.theme().secondary_foreground)
        .child(tag)
}

/// One harness that has the Resource, as the harnesses popover lists it: a row for each thing
/// to type there.
#[derive(Clone, Debug, Eq, PartialEq)]
struct HarnessRow {
    harness: HarnessId,
    /// "from plugin cloudflare", "Update available", "not synced", "off in Kitling".
    note: Option<SharedString>,
    /// The command's position among the Run with lines, and what to type.
    command: Option<(usize, SharedString)>,
}

/// The popover's rows: the harnesses the person turned on, then the ones that load a copy
/// though turned off.
fn harness_rows(
    turned_on: &[HarnessId],
    turned_off: &[HarnessId],
    run_with: Option<&RunWith>,
    facts: &[InstallationFact],
    not_synced: &[HarnessId],
) -> Vec<HarnessRow> {
    let lines = run_with.map_or(&[][..], |run| &run.lines);
    let mut rows = Vec::with_capacity(turned_on.len() + turned_off.len());
    for (harnesses, off) in [(turned_on, false), (turned_off, true)] {
        for &harness in harnesses {
            let mut notes: Vec<&str> = Vec::new();
            for fact in facts.iter().filter(|fact| fact.harness == harness) {
                if let Some(status) = fact.status
                    && !notes.contains(&status)
                {
                    notes.push(status);
                }
            }
            if not_synced.contains(&harness) {
                notes.push(NOT_SYNCED);
            }
            if off {
                notes.push(OFF_IN_KITLING);
            }
            let row = |place: Option<&SharedString>, command| {
                let note = place
                    .map(SharedString::as_ref)
                    .into_iter()
                    .chain(notes.iter().copied())
                    .collect::<Vec<_>>()
                    .join(", ");
                HarnessRow {
                    harness,
                    note: (!note.is_empty()).then(|| note.into()),
                    command,
                }
            };
            let before = rows.len();
            rows.extend(
                lines
                    .iter()
                    .enumerate()
                    .filter(|(_, line)| line.harnesses.contains(&harness))
                    .map(|(index, line)| {
                        row(line.place.as_ref(), Some((index, line.text.clone())))
                    }),
            );
            if rows.len() == before {
                rows.push(row(None, None));
            }
        }
    }
    rows
}

/// A harness that keeps a copy of its own.
const NOT_SYNCED: &str = "not synced";
/// A turned-off harness that still loads a copy another harness's folder holds.
const OFF_IN_KITLING: &str = "off in Kitling";

fn delivered_to(count: usize) -> String {
    if count == 1 {
        "Delivered to 1 harness".to_owned()
    } else {
        format!("Delivered to {count} harnesses")
    }
}

/// The harnesses that have the Resource, as a stack of marks that opens the list of them: each
/// by name, with its status and its own command to copy.
fn harnesses_chip(
    shown: Vec<HarnessId>,
    rows: Vec<HarnessRow>,
    run_with: Option<Arc<RunWith>>,
    view: &WeakEntity<ResourceDetailView>,
    inspector: Entity<ResourceInspectorView>,
    cx: &App,
) -> impl IntoElement {
    let title = SharedString::from(delivered_to(shown.len()));
    let names = shown
        .iter()
        .map(|harness| runtime::harness_catalog::display_name(*harness))
        .collect::<Vec<_>>();
    let view = view.clone();
    Popover::new("resource-harnesses-popover")
        .anchor(gpui::Anchor::TopLeft)
        .trigger(
            chip_button("resource-harnesses-chip")
                .accessibility_label(format!(
                    "Delivered to {}",
                    crate::presenters::join_names(&names)
                ))
                .child(
                    HarnessAvatarStack::new("resource-harnesses-stack", shown)
                        .small()
                        .cutout(cx.theme().secondary),
                )
                .child(Icon::new(IconName::ChevronDown).xsmall()),
        )
        .content(move |_, _, cx| {
            harnesses_popover(&title, &rows, run_with.as_deref(), &view, &inspector, cx)
        })
}

fn harnesses_popover(
    title: &SharedString,
    rows: &[HarnessRow],
    run_with: Option<&RunWith>,
    view: &WeakEntity<ResourceDetailView>,
    inspector: &Entity<ResourceInspectorView>,
    cx: &App,
) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    v_flex()
        .id("resource-harnesses-list")
        .test_support()
        .role(Role::Group)
        .aria_label(title.clone())
        .min_w(px(HARNESSES_POPOVER_MIN_WIDTH))
        .max_w(px(HARNESSES_POPOVER_MAX_WIDTH))
        .gap_1()
        .text_xs()
        .child(
            h_flex()
                .justify_between()
                .gap_4()
                .pb_1()
                .text_color(muted)
                .child(title.clone())
                .children(run_with.map(|run| div().pr(px(CHIP_PADDING)).child(run.label))),
        )
        .children(
            rows.iter()
                .enumerate()
                .map(|(index, row)| harness_row(index, row, view, inspector.read(cx), cx)),
        )
        .when_some(run_with.and_then(|run| run.hint.clone()), |this, hint| {
            this.child(
                div()
                    .id("resource-run-with-hint")
                    .test_support()
                    .role(Role::Label)
                    .aria_label(hint.clone())
                    .pt_1()
                    .text_color(muted)
                    .child(hint),
            )
        })
        .into_any_element()
}

const HARNESSES_POPOVER_MIN_WIDTH: f32 = 260.;
const HARNESSES_POPOVER_MAX_WIDTH: f32 = 420.;

/// "Claude Code, from plugin cloudflare" and its command, which copies when pressed.
fn harness_row(
    index: usize,
    row: &HarnessRow,
    view: &WeakEntity<ResourceDetailView>,
    inspector: &ResourceInspectorView,
    cx: &App,
) -> impl IntoElement {
    let name = runtime::harness_catalog::display_name(row.harness);
    let label = row
        .note
        .as_ref()
        .map_or_else(|| name.to_owned(), |note| format!("{name}, {note}"));
    h_flex()
        .id(("resource-harness-row", index))
        .test_support()
        .role(Role::Group)
        .aria_label(label)
        .justify_between()
        .gap_4()
        .min_h(px(CHIP_HEIGHT))
        .child(
            h_flex()
                .min_w_0()
                .gap_2()
                .child(harness_icons::icon_with_size(
                    row.harness,
                    cx.theme().mode.is_dark(),
                    px(14.),
                ))
                .child(div().flex_none().child(name))
                .when_some(row.note.clone(), |this, note| {
                    this.child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(cx.theme().muted_foreground)
                            .child(note),
                    )
                }),
        )
        .when_some(row.command.clone(), |this, (line, text)| {
            let copied = inspector.invocation_copied(line);
            this.child(
                quiet_chip_button(("resource-copy-run-with", index), cx)
                    .accessibility_label(if copied {
                        COPIED.to_owned()
                    } else {
                        format!("Copy {text} for {name}")
                    })
                    .flex_none()
                    .child(command_words(text, copied, cx))
                    .child(copy_mark(copied, cx))
                    .on_click(emit_on_click(
                        view.clone(),
                        ResourceDetailEvent::CopyRunWith(line),
                    )),
            )
        })
}

/// A command in monospace, or "Copied" in the same space, so nothing beside it moves.
fn command_words(text: SharedString, copied: bool, cx: &App) -> impl IntoElement {
    div()
        .relative()
        .min_w(px(COPIED_WIDTH))
        .child(
            div()
                .max_w(px(COMMAND_MAX_WIDTH))
                .truncate()
                .font_family(cx.theme().mono_font_family.clone())
                .when(copied, gpui::Styled::invisible)
                .child(text),
        )
        .when(copied, |this| {
            this.child(
                h_flex()
                    .absolute()
                    .inset_0()
                    .items_center()
                    .justify_center()
                    .child(COPIED),
            )
        })
}

/// Fits [`COPIED`] over a shorter command.
const COPIED_WIDTH: f32 = 42.;
const COMMAND_MAX_WIDTH: f32 = 240.;

fn copy_mark(copied: bool, cx: &App) -> impl IntoElement {
    if copied {
        Icon::new(IconName::Check)
            .xsmall()
            .text_color(cx.theme().success)
    } else {
        Icon::new(IconName::Copy).xsmall()
    }
}

/// "Not delivered yet", with the way on when the details own it.
fn not_delivered_chip(
    set_up: Option<(&'static str, ResourceDetailEvent)>,
    view: &WeakEntity<ResourceDetailView>,
    cx: &App,
) -> impl IntoElement {
    h_flex()
        .h(px(CHIP_HEIGHT))
        .pl(px(CHIP_PADDING))
        .map(|this| {
            if set_up.is_some() {
                this.rounded(px(CHIP_HEIGHT / 2.)).bg(cx.theme().secondary)
            } else {
                this.pr(px(CHIP_PADDING))
            }
        })
        .child(
            div()
                .id("resource-not-delivered")
                .test_support()
                .role(Role::Label)
                .aria_label(NOT_DELIVERED)
                .child(NOT_DELIVERED),
        )
        .when_some(set_up, |this, (label, event)| {
            this.child(
                quiet_chip_button("resource-set-up-harnesses", cx)
                    .label(label)
                    .child(Icon::new(IconName::ChevronRight).xsmall())
                    .text_color(cx.theme().foreground)
                    .on_click(emit_on_click(view.clone(), event)),
            )
        })
}

/// The way to the shared tag picker on this Resource: "+ Tag" while it has no tag, a lone `+`
/// after its tags.
fn add_tag_control(
    tags: &[String],
    picker: DetailTagPicker,
    view: &WeakEntity<ResourceDetailView>,
    cx: &App,
) -> impl IntoElement {
    let counts: BTreeMap<String, usize> = tags.iter().map(|tag| (tag.clone(), 1)).collect();
    let trigger = quiet_chip_button("resource-detail-tag-trigger", cx)
        .icon(IconName::Plus)
        .accessibility_label(ADD_TAG_LABEL)
        .map(|trigger| {
            if tags.is_empty() {
                trigger.label(ADD_TAG_PROMPT)
            } else {
                trigger.px_0().w(px(CHIP_HEIGHT)).tooltip(ADD_TAG_LABEL)
            }
        });
    let open_view = view.clone();
    let toggle_view = view.clone();
    let add_view = view.clone();
    let resource_id = picker.resource_id;
    let library_tags = picker.library_tags;
    let input = picker.input;
    Popover::new("resource-detail-tag-popover")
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
        })
}

/// The version in use, "Version 4 ⌄", whose menu is read when it opens.
fn version_chip(
    fact: VersionPickerFact,
    view: &WeakEntity<ResourceDetailView>,
    cx: &App,
) -> impl IntoElement {
    let VersionPickerFact { label, picker } = fact;
    let menu_view = view.clone();
    let opened = view.clone();
    quiet_chip_button("resource-versions-fact", cx)
        .label(label.clone())
        .child(Icon::new(IconName::ChevronDown).xsmall())
        .accessibility_label(trigger_accessible_name(&label))
        .min_w_0()
        .dropdown_menu(move |menu, window, cx| {
            // The list arrives after the menu opens: its items are made again from it.
            let view = menu_view.clone();
            cx.observe_in(&picker, window, move |menu, picker, window, cx| {
                let view = view.clone();
                menu.rebuild(window, cx, move |menu, _, cx| {
                    version_menu_items(menu, &picker, &view, cx)
                });
            })
            .detach();
            version_menu_items(menu, &picker, &menu_view, cx)
        })
        .on_open_change(move |open, _, cx| {
            if *open {
                let _ = opened.update(cx, |_, cx| cx.emit(ResourceDetailEvent::OpenVersionMenu));
            }
        })
}

/// The Versions menu: the published versions, newest first, the one in use checked; or the
/// list's loading or failure; then Show full history.
fn version_menu_items(
    menu: PopupMenu,
    picker: &Entity<VersionPicker>,
    view: &WeakEntity<ResourceDetailView>,
    cx: &App,
) -> PopupMenu {
    let menu = match picker.read(cx).list() {
        PickerList::Idle | PickerList::Loading => {
            menu.item(PopupMenuItem::new(LOADING_VERSIONS).disabled(true))
        }
        PickerList::Failed => menu.item(PopupMenuItem::new(VERSIONS_LOAD_FAILED).disabled(true)),
        PickerList::Loaded(versions) => versions.iter().fold(menu, |menu, version| {
            let title: SharedString = version.title().into();
            let detail: SharedString = version.detail().into();
            let revision_id = version.revision_id.clone();
            let view = view.clone();
            menu.item(
                PopupMenuItem::element(move |_, cx| {
                    v_flex().min_w_0().child(title.clone()).child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(detail.clone()),
                    )
                })
                .accessibility_label(version.accessible_name())
                .checked(version.is_current)
                .disabled(!version.usable)
                .on_click(move |_, window, cx| {
                    let event = ResourceDetailEvent::ChooseVersion(revision_id.clone());
                    let _ = view.update(cx, |view, cx| {
                        // Focus stays in the details, even when the menu was opened by a click
                        // from the list.
                        view.heading_focus.focus(window, cx);
                        cx.emit(event);
                    });
                }),
            )
        }),
    };
    menu.item(PopupMenuItem::separator())
        .item(view_item(view, SHOW_FULL_HISTORY, |_, _, cx| {
            cx.emit(ResourceDetailEvent::ShowVersionHistory);
        }))
}
/// See changes' glyph: a file with + and −.
const SEE_CHANGES_ICON_PATH: &str = "ui/file-diff.svg";

/// The follow banner's See changes: an icon button whose tooltip is its accessible name,
/// opening Version history on the waiting update.
fn see_changes_button(view: WeakEntity<ResourceDetailView>, cx: &App) -> impl IntoElement {
    icon_button(
        "resource-follow-banner-see-changes",
        crate::routes::discover::sources::source_presenters::SEE_CHANGES,
        Icon::empty().path(SEE_CHANGES_ICON_PATH),
        cx,
    )
    .xsmall()
    .on_click(emit_on_click(view, ResourceDetailEvent::SeeWaitingUpdate))
}

const DAMAGED_TITLE: &str = "Files in your Library were changed or removed";
const DAMAGED_BODY: &str =
    "You’re seeing the saved copy of the current version. Restore it to replace what changed.";
const RESTORE_FILES: &str = "Restore files";

/// The banner under the facts while the Resource's own files are damaged: what is shown instead,
/// and Restore files.
pub(super) fn render_damaged_banner(view: &WeakEntity<ResourceDetailView>) -> AnyElement {
    Notice::new("resource-damaged-banner", DAMAGED_TITLE)
        .body(DAMAGED_BODY)
        .action(
            app_button("resource-damaged-banner-restore", ButtonRole::Primary)
                .label(RESTORE_FILES)
                .on_click(banner_action(
                    view.clone(),
                    Banner::Damaged,
                    ResourceDetailEvent::RestoreFiles,
                )),
        )
        .into_any_element()
}

/// The banner under the facts when the source's updates wait (`follow_banner`): what happened in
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
    Notice::new("resource-follow-banner", title)
        .body(body)
        .when(see_changes, |this| {
            this.action(see_changes_button(view.clone(), cx))
        })
        .when(resume, |this| {
            this.action(
                app_button("resource-follow-banner-resume", ButtonRole::Neutral)
                    .label(crate::routes::discover::sources::source_presenters::RESUME_UPDATES)
                    .on_click(banner_action(
                        view.clone(),
                        Banner::Follow,
                        ResourceDetailEvent::ResumeUpdates,
                    )),
            )
        })
        .when(use_update, |this| {
            this.action(
                app_button("resource-follow-banner-use-update", ButtonRole::Primary)
                    .label(USE_UPDATE)
                    .on_click(banner_action(
                        view.clone(),
                        Banner::Follow,
                        ResourceDetailEvent::UseSourceUpdate,
                    )),
            )
        })
        .into_any_element()
}

/// The banner under the facts while the skill's update waits on its eval check: a spinner
/// while the check runs, what it runs or found, then its buttons (See cases, Run check again,
/// Use the update anyway) as the state offers them.
pub(super) fn render_update_check_banner(
    banner: crate::routes::evals::waiting_update::UpdateCheckBanner,
    view: &WeakEntity<ResourceDetailView>,
) -> AnyElement {
    use crate::routes::evals::waiting_update::{UpdateCheckAction, UpdateCheckBanner};
    let UpdateCheckBanner {
        title,
        body,
        checking,
        actions,
    } = banner;
    Notice::new("resource-update-check-banner", title)
        .body(body)
        .when(checking, |this| {
            this.leading(gpui_component::spinner::Spinner::new().xsmall())
        })
        .actions(actions.into_iter().map(|action| {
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
        }))
        .into_any_element()
}

/// The banner under the facts while the Resource waits for a yes on more tools: who asks for
/// what, the tools, a line saying what already happened, then Don't allow and Allow.
pub(super) fn render_request_banner(
    banner: crate::routes::library::request_presenters::RequestBanner,
    view: &WeakEntity<ResourceDetailView>,
    cx: &App,
) -> AnyElement {
    use crate::routes::discover::install::install_sheet_presenters::{ALLOW, DONT_ALLOW};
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

/// The harnesses the person turned on, and the others. With none of them on (before Setup, or a
/// project's own), no harness is singled out.
fn split_turned_off(
    harnesses: &[HarnessId],
    turned_on: &[HarnessId],
) -> (Vec<HarnessId>, Vec<HarnessId>) {
    let (on, off) = harnesses
        .iter()
        .copied()
        .partition::<Vec<_>, _>(|harness| turned_on.contains(harness));
    if on.is_empty() { (off, on) } else { (on, off) }
}

/// The not-delivered chip's way on: before Setup is confirmed, Finish setup opens Setup;
/// after it, Choose harnesses opens Settings' Harnesses page.
pub(crate) const fn set_up_action(stage: SetupStage) -> (&'static str, ResourceDetailEvent) {
    match stage {
        SetupStage::NotSetUp => (FINISH_SETUP, ResourceDetailEvent::FinishSetup),
        SetupStage::LibraryOnly | SetupStage::Delivering => {
            (CHOOSE_HARNESSES, ResourceDetailEvent::SetUpHarnesses)
        }
    }
}

/// Whether a source line asks something of the user or says what went wrong, so it takes a row
/// of its own rather than a chip.
const fn needs_user(line: &SourceLine) -> bool {
    line.flagged || line.action.is_some() || line.failure.is_some() || line.note.is_some()
}

/// The source line: "acme/skills" with Up to date on its tooltip, "acme/skills: Update
/// available ›", which opens Settings → Sources, "⚑ acme/skills: Unavailable" with Try
/// again, "⚑ …: Folder moved" with Change source folder, "…: Offline, checked 2h ago", or "…:
/// Checking".
#[expect(
    clippy::too_many_lines,
    reason = "One line and its actions, read top to bottom"
)]
fn source_status_line(
    line: SourceLine,
    view: WeakEntity<ResourceDetailView>,
    cx: &App,
) -> impl IntoElement {
    // A busy Open marketplace shows on its button; any other busy line is a check.
    let opening = line.busy && line.action.is_some_and(SourceAction::opens_marketplace);
    // Add or Skip on new skills shows on its buttons too.
    let answering = line.busy && line.action == Some(SourceAction::AddNewMembers);
    let status = line.status.clone();
    let failure = line.failure;
    let note = line.note;
    // Up to date is the usual state: only the name shows, its tooltip and spoken label say it.
    let up_to_date = line.mark == "✓ ";
    // The mark (✓, ⚑, ‖) is decoration: the words already say what it stands for.
    let spoken = line
        .text
        .strip_prefix(line.mark)
        .unwrap_or(&line.text)
        .to_owned();
    let shown = if up_to_date {
        spoken
            .strip_suffix(&format!(": {status}"))
            .unwrap_or(&spoken)
            .to_owned()
    } else {
        line.text
    };
    let up_to_date_tooltip = SharedString::from(status.clone());
    // An update is the whole source's, so it is taken where the source is listed.
    let opens_sources = line.action == Some(SourceAction::Update);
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
                crate::routes::discover::sources::source_presenters::CHECKING,
                gpui_component::spinner::Spinner::new().xsmall(),
            ))
        })
        .child(if opens_sources {
            let view = view.clone();
            quiet_open_button("resource-source-line-action", shown.clone(), cx)
                .xsmall()
                .ml_neg_1()
                .accessibility_label(format!("{shown}, opens Sources"))
                .on_click(move |_, _, cx| {
                    let _ = view.update(cx, |_, cx| cx.emit(ResourceDetailEvent::ShowSources));
                })
                .into_any_element()
        } else {
            div()
                .id("resource-source-name")
                .min_w_0()
                .truncate()
                .when(up_to_date, |this| {
                    this.tooltip(move |window, cx| {
                        Tooltip::new(up_to_date_tooltip.clone()).build(window, cx)
                    })
                })
                .when(line.flagged, |this| {
                    this.font_medium().text_color(cx.theme().warning)
                })
                .child(shown)
                .into_any_element()
        })
        .when_some(line.action.filter(|_| !opens_sources), |this, action| {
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
                                    crate::routes::discover::sources::source_presenters::new_members_action_label(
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
            this.child(
                app_button("resource-source-line-action", ButtonRole::Neutral)
                    .label(if opening {
                        crate::routes::discover::sources::source_presenters::OPENING_MARKETPLACE
                    } else {
                        action.label()
                    })
                    .xsmall()
                    .loading(opening)
                    .on_click(move |_, _, cx| {
                        let event = match action {
                            SourceAction::Update => ResourceDetailEvent::ShowSources,
                            SourceAction::TryAgain => ResourceDetailEvent::CheckForUpdates,
                            SourceAction::ChangeSourceFolder => {
                                ResourceDetailEvent::ChangeSourceFolder
                            }
                            SourceAction::OpenMarketplace | SourceAction::SeeCurrentPlugins => {
                                ResourceDetailEvent::OpenMarketplace
                            }
                            SourceAction::AddNewMembers => ResourceDetailEvent::AddNewMembers,
                            SourceAction::SkipNewMembers => ResourceDetailEvent::SkipNewMembers,
                        };
                        let _ = view.update(cx, |_, cx| cx.emit(event));
                    }),
            )
        });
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

/// The Permissions row:
/// - `AsksBeforeRunning`: "Asks before running tools" with a quiet Allow;
/// - `Unreadable`: a warning strip, "Tool permissions can't be read, so not sent until
///   allowed", with a neutral Allow.
fn permissions_row(
    state: PermissionsFact,
    view: WeakEntity<ResourceDetailView>,
    cx: &App,
) -> AnyElement {
    let text = state.text();
    match state {
        PermissionsFact::AsksBeforeRunning => h_flex()
            .id("resource-declined-permissions")
            .test_support()
            .role(Role::Status)
            .aria_label(text)
            .min_w_0()
            .items_center()
            .gap_1()
            .child(div().min_w_0().truncate().child(text))
            .child(
                quiet_button("resource-declined-permissions-allow", cx)
                    .label(ALLOW_PERMISSIONS)
                    .accessibility_label(ALLOW_PERMISSIONS_LABEL)
                    .xsmall()
                    .on_click(emit_on_click(view, ResourceDetailEvent::AllowPermissions)),
            )
            .into_any_element(),
        PermissionsFact::Unreadable => warning_strip(h_flex(), cx)
            .id("resource-declined-permissions")
            .test_support()
            .role(Role::Status)
            .aria_label(text)
            .child(warning_words(text, cx))
            .child(
                app_button("resource-declined-permissions-allow", ButtonRole::Neutral)
                    .label(ALLOW_PERMISSIONS)
                    .accessibility_label(ALLOW_PERMISSIONS_LABEL)
                    .xsmall()
                    .on_click(emit_on_click(view, ResourceDetailEvent::AllowPermissions)),
            )
            .into_any_element(),
    }
}

/// The Permissions row's button, and its accessible name.
const ALLOW_PERMISSIONS: &str = "Allow";
pub(crate) const ALLOW_PERMISSIONS_LABEL: &str = "Allow its tool permissions";

/// "Not sent to Cursor" with Send, or "Codex uses its own version" with Undo: a Target deselected
/// at install or by Keep both, and the way back.
fn excluded_line(
    index: usize,
    ExcludedTarget { text, include }: ExcludedTarget,
    view: WeakEntity<ResourceDetailView>,
) -> impl IntoElement {
    h_flex()
        .id(("resource-excluded-target", index))
        .test_support()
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
            .label(include)
            .xsmall()
            .on_click(move |_, _, cx| {
                let _ = view.update(cx, |_, cx| {
                    cx.emit(ResourceDetailEvent::IncludeTarget(index));
                });
            }),
        )
}

/// "Claude Code already has a CLAUDE.md" with Replace and Keep: the harness's global instruction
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

/// Residual copies automatic sync left alone, as the details show them.
#[derive(Clone, Default)]
pub(super) struct TakenCopies {
    /// One line each, in the detail's order, so a line's position names its copy.
    pub(super) lines: Arc<[TakenCopyLine]>,
    /// The Targets the lines name, whose copies the attention count leaves out.
    pub(super) targets: Arc<[String]>,
    /// The harnesses of those Targets, which the harnesses popover marks as not synced.
    pub(super) harnesses: Arc<[HarnessId]>,
}

/// One residual "Not synced: …" copy line, and why Kitling could not update it when it tried.
#[derive(Clone)]
pub(super) struct TakenCopyLine {
    pub(super) text: SharedString,
    pub(super) reason: Option<SharedString>,
    pub(super) kind: TakenCopyKind,
}

/// One residual "Not synced: …" line for a copy automatic sync left alone:
/// - `CouldntUpdate`: reason on hover, no action buttons;
/// - `NameInUse`: `Open` (the other Resource) and `Keep theirs`;
/// - `Unreadable`: `Show in Finder`;
/// - `UntrustedProject`: `Review project`;
/// - `EditedBesidePlugin`: `Keep mine` and `Move to Trash`;
/// - `BrokenLink`: `Remove link`;
/// - `LinkOutside`: `Replace link with Kitling's copy` and `Show in Finder`;
/// - `NameTaken`: `Review`;
fn taken_copy_line(
    index: usize,
    line: &TakenCopyLine,
    view: &WeakEntity<ResourceDetailView>,
    cx: &App,
) -> AnyElement {
    let text = div().min_w_0().child(line.text.clone());
    let words = match line.reason.clone() {
        Some(reason) => text
            .id(("resource-taken-copy-reason", index))
            .tooltip(move |window, cx| Tooltip::new(reason.clone()).build(window, cx))
            .into_any_element(),
        None => text.into_any_element(),
    };
    warning_strip(h_flex(), cx)
        .id(("resource-taken-copy", index))
        .test_support()
        .role(Role::Group)
        .aria_label(line.text.clone())
        .child(warning_words(words, cx))
        .children(taken_copy_actions(index, line.kind, view))
        .into_any_element()
}

/// Two action buttons side by side on a residual copy line.
fn button_pair(first: impl IntoElement, second: impl IntoElement) -> AnyElement {
    h_flex()
        .flex_none()
        .items_center()
        .gap_2()
        .child(first)
        .child(second)
        .into_any_element()
}

/// The action buttons a residual copy line of `kind` offers, by its position among the
/// detail's taken copies.
fn taken_copy_actions(
    index: usize,
    kind: TakenCopyKind,
    view: &WeakEntity<ResourceDetailView>,
) -> Option<AnyElement> {
    let action_button = |id: &'static str, label: &'static str, event: ResourceDetailEvent| {
        app_button((id, index), ButtonRole::Neutral)
            .label(label)
            .xsmall()
            .on_click(emit_on_click(view.clone(), event))
    };
    match kind {
        TakenCopyKind::CouldntUpdate => None,
        TakenCopyKind::NameInUse => Some(button_pair(
            action_button(
                "resource-taken-copy-open",
                OPEN_OTHER_RESOURCE,
                ResourceDetailEvent::OpenTakenCopyHolder(index),
            ),
            action_button(
                "resource-taken-copy-keep",
                KEEP_THEIRS,
                ResourceDetailEvent::KeepTakenCopy(index),
            ),
        )),
        TakenCopyKind::Unreadable => Some(
            action_button(
                "resource-taken-copy-show",
                SHOW_COPY_IN_FINDER,
                ResourceDetailEvent::ShowTakenCopy(index),
            )
            .into_any_element(),
        ),
        TakenCopyKind::UntrustedProject => Some(
            action_button(
                "resource-taken-copy-review-project",
                REVIEW_PROJECT,
                ResourceDetailEvent::ReviewTakenCopyProject(index),
            )
            .into_any_element(),
        ),
        TakenCopyKind::EditedBesidePlugin => Some(button_pair(
            action_button(
                "resource-taken-copy-keep-mine",
                KEEP_MINE,
                ResourceDetailEvent::KeepTakenCopy(index),
            ),
            action_button(
                "resource-taken-copy-trash",
                MOVE_TO_TRASH,
                ResourceDetailEvent::TrashTakenCopy(index),
            ),
        )),
        TakenCopyKind::BrokenLink => Some(
            action_button(
                "resource-taken-copy-remove-link",
                REMOVE_LINK,
                ResourceDetailEvent::RemoveTakenCopyLink(index),
            )
            .into_any_element(),
        ),
        TakenCopyKind::LinkOutside => Some(button_pair(
            action_button(
                "resource-taken-copy-replace-link",
                REPLACE_LINK,
                ResourceDetailEvent::RemoveTakenCopyLink(index),
            ),
            action_button(
                "resource-taken-copy-show",
                SHOW_COPY_IN_FINDER,
                ResourceDetailEvent::ShowTakenCopy(index),
            ),
        )),
        TakenCopyKind::NameTaken => Some(
            action_button(
                "resource-taken-copy-review",
                REVIEW,
                ResourceDetailEvent::ReviewTakenCopy(index),
            )
            .into_any_element(),
        ),
    }
}

/// "Codex is using AGENTS.override.md instead", or "Cursor also loads this from Claude Code":
/// what a harness does whatever Kitling delivers to it. No actions.
fn delivery_note(index: usize, text: SharedString) -> impl IntoElement {
    div()
        .id(("resource-delivery-note", index))
        .test_support()
        .role(Role::Status)
        .aria_label(text.clone())
        .min_w_0()
        .truncate()
        .child(text)
}

/// "Claude Code plugin ⓘ" with Remove copy and Uninstall plugin: the harness loads the
/// Resource from its own plugin, and Kitling's copy there can go. The reason is the ⓘ tooltip,
/// which keyboard users reach by focusing it. What follows replaces itself in place: Remove copy
/// (asks first), busy while it runs, then "Copy removed", or why nothing was removed with Try
/// again; an edited copy only says so, and offers no removal: its taken copy line offers the
/// choices. Uninstall plugin (asks first) runs the harness's own uninstall for the whole plugin,
/// busy while it runs, then "Plugin uninstalled", or "Couldn't uninstall" with Try again.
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
        uninstall,
        ..
    } = line;
    let uninstall_view = view.clone();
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
                .when(retry, |this| this.child(remove(TRY_AGAIN))),
        })
        .children(
            uninstall
                .map(|uninstall| plugin_uninstall_controls(index, uninstall, &uninstall_view, cx)),
        )
}

/// What follows a plugin line for its Uninstall plugin, in place: the action, busy while the
/// harness's command runs, then "Plugin uninstalled", or why not with Try again.
fn plugin_uninstall_controls(
    index: usize,
    uninstall: PluginUninstallState,
    view: &WeakEntity<ResourceDetailView>,
    cx: &App,
) -> AnyElement {
    let button = |label: &'static str| {
        let view = view.clone();
        app_button(
            ("resource-plugin-provided-uninstall", index),
            ButtonRole::Neutral,
        )
        .label(label)
        .xsmall()
        .on_click(move |_, _, cx| {
            let _ = view.update(cx, |_, cx| {
                cx.emit(ResourceDetailEvent::UninstallPlugin(index));
            });
        })
    };
    let status = |label: SharedString, tone: Tone, icon: IconName| {
        status_line(
            ("resource-plugin-uninstall-status", index),
            label,
            tone,
            icon,
            cx,
        )
    };
    match uninstall {
        PluginUninstallState::Offered => button(UNINSTALL_PLUGIN).into_any_element(),
        PluginUninstallState::Running => button(UNINSTALLING_PLUGIN)
            .icon(IconName::LoaderCircle)
            .loading(true)
            .into_any_element(),
        PluginUninstallState::Uninstalled => {
            status(PLUGIN_UNINSTALLED.into(), Tone::Neutral, IconName::Check).into_any_element()
        }
        PluginUninstallState::Failed(reason) => h_flex()
            .items_center()
            .gap_2()
            .child(status(
                plugin_uninstall_failed(&reason).into(),
                Tone::Warning,
                IconName::TriangleAlert,
            ))
            .child(button(TRY_AGAIN))
            .into_any_element(),
    }
}

/// The one delivery exception: "Latest version not in Codex yet" / "Needs review in Codex", or
/// an outside change with View change, which opens the version history. An outside change is
/// information, not a warning, so it reads muted with View change as its button; accent stays
/// reserved for selection.
fn exception_line(
    exception: &DeliveryException,
    view: WeakEntity<ResourceDetailView>,
    cx: &App,
) -> impl IntoElement {
    let (text, action) = delivery_exception_copy(exception);
    let changed_outside = matches!(exception, DeliveryException::ChangedOutside { .. });
    let row = if changed_outside {
        h_flex().items_center().gap_2()
    } else {
        warning_strip(h_flex(), cx)
    };
    row.id("resource-delivery-exception")
        .test_support()
        .role(Role::Status)
        .aria_label(text.clone())
        .child(if changed_outside {
            div().child(text).into_any_element()
        } else {
            warning_words(text, cx).into_any_element()
        })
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

#[cfg(test)]
mod tests {
    use super::{HarnessRow, harness_rows, split_turned_off};
    use crate::routes::resources::run_with::{RUN_WITH, RunWith, RunWithLine};

    /// A turned-off harness that reads the shared folder does load the skill: it is named, apart from
    /// the ones the person turned on.
    #[test]
    fn a_turned_off_harness_that_loads_a_copy_is_named_apart() {
        use domain::harness::HarnessId::{Codex, Cursor, Gemini};

        assert_eq!(
            split_turned_off(&[Codex, Cursor, Gemini], &[Codex]),
            (vec![Codex], vec![Cursor, Gemini])
        );
        assert_eq!(
            split_turned_off(&[Codex, Cursor], &[]),
            (vec![Codex, Cursor], Vec::new()),
            "before Setup none is singled out"
        );
    }

    /// Each harness has its own command to copy, one row per place it has a copy in; one that
    /// only its model starts, or that is turned off, is still listed.
    #[test]
    fn the_harnesses_list_gives_each_harness_its_own_command() {
        use domain::harness::HarnessId::{Amp, ClaudeCode, Codex, Cursor};

        let line = |text: &'static str, place: Option<&'static str>, harnesses: &[_]| RunWithLine {
            text: text.into(),
            place: place.map(Into::into),
            harnesses: harnesses.to_vec(),
        };
        let run = RunWith {
            label: RUN_WITH,
            lines: vec![
                line("/deploy", None, &[ClaudeCode, Cursor]),
                line("$deploy", None, &[Codex]),
                line("$deploy", Some("in ember"), &[Codex]),
            ],
            hint: None,
        };
        let row = |harness, note: Option<&'static str>, command: Option<(usize, &'static str)>| {
            HarnessRow {
                harness,
                note: note.map(Into::into),
                command: command.map(|(index, text)| (index, text.into())),
            }
        };
        assert_eq!(
            harness_rows(
                &[Amp, ClaudeCode, Codex],
                &[Cursor],
                Some(&run),
                &[],
                &[ClaudeCode]
            ),
            [
                row(Amp, None, None),
                row(ClaudeCode, Some("not synced"), Some((0, "/deploy"))),
                row(Codex, None, Some((1, "$deploy"))),
                row(Codex, Some("in ember"), Some((2, "$deploy"))),
                row(Cursor, Some("off in Kitling"), Some((0, "/deploy"))),
            ]
        );
    }
}
