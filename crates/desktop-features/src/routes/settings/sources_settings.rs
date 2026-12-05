//! Settings → Sources (design spec S8a): one "Update automatically" switch (off, sources are
//! still checked daily and an update waits for Update on its skill) and the list of git
//! sources, each named by owner/repository with its status ("‖ Paused" included), a menu
//! (Check now, Pause or Resume updates, Remove), and its full address in a tooltip. A
//! marketplace plugin is titled by its plugin name, with its marketplace in the muted line. A
//! row's one fix sits on it: Try again for an unavailable or unreachable source, Open
//! marketplace for a moved plugin. Remove asks first, naming what the
//! source brings (S8b: "Its 2 skills and 1 agent stay, without updates."). Kitling picks are
//! not listed. Before the list loads it shows skeleton rows; a failed read says so with Retry;
//! a check that failed as a whole says "Couldn't check" with Retry, the list kept; a failed
//! action says so on its row. Empty: "No sources yet" + Add from Git.

use super::settings_view::{settings_group, settings_row_with_leading};
use crate::actions::AddFromGit;
use crate::features::github_connection::{
    self, CHOOSE_ORGANIZATIONS, DISCONNECT, DISCONNECT_AND_REVOKE, DISCONNECT_DETAIL,
    DISCONNECT_TITLE, GITHUB_ICON_PATH, GitHubAction, Place, code_chip, github_line, perform,
};
use crate::routes::library::add_from_git::ADD_TITLE;
use crate::routes::library::harness_plugins::HarnessPlugins;
use crate::routes::library::install_sheet_presenters::RETRY;
use crate::routes::library::library_projection::kind_index;
use crate::routes::library::library_route::SourceFilter;
use crate::routes::library::library_session_controller::LibrarySessionController;
use crate::routes::library::source_presenters::{
    CHECK_NOW, OPENING_MARKETPLACE, PAUSE_UPDATES, RESUME_UPDATES, SourceAction, SourceLine,
    checked_ago, list_name, source_line,
};
use crate::routes::library::source_presenters::{CHECKING, COULDNT_CHECK};
use crate::routes::library::sources_state::{
    SourceActionFailure, SourcesLoad, SourcesState, listed_in_settings,
};
use crate::routes::resources::resource_route::ResourceRoute;
use desktop_app::github_session::{GitHubSession, GitHubState};
use desktop_app::preference_writer::{set_update_automatically, update_automatically};
use desktop_ui::primitives::button::{ButtonRole, button as app_button, toolbar_button};
use desktop_ui::primitives::feedback::busy_indicator;
use desktop_ui::primitives::setting_row::SettingRow;
use desktop_ui::primitives::status::muted_line;
use domain::resource::ResourceKind;
use domain::trust::visible_text;
use engine::upstream::UpstreamSourceStatus;
use gpui::{
    App, Context, Entity, IntoElement, ParentElement as _, Render, Role, SharedString, Styled as _,
    Subscription, WeakEntity, Window, div, prelude::*, px,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    Disableable as _, Icon, IconName, Sizable as _,
    button::ButtonVariants as _,
    menu::{DropdownMenu as _, PopupMenuItem},
    skeleton::Skeleton,
    spinner::Spinner,
    switch::Switch,
    tooltip::Tooltip,
    v_flex,
};
use std::sync::Arc;

pub(crate) const UPDATE_AUTOMATICALLY: &str = "Update automatically";
/// What Update automatically does, under its title.
pub(crate) const UPDATE_AUTOMATICALLY_DETAIL: &str =
    "New versions apply on their own. A skill you edited, and new skills, wait for you.";
pub(crate) const NO_SOURCES: &str = "No sources yet";
pub(crate) const COULDNT_READ: &str = "Couldn't read sources";
pub(crate) const LOADING_SOURCES: &str = "Loading sources";
/// Remove (S8b): the confirmation's button, for a source with nothing to delete.
pub(crate) const REMOVE: &str = "Remove";
/// The row menu item: it opens a choice, so it ends in an ellipsis.
pub(crate) const REMOVE_ELLIPSIS: &str = "Remove…";
/// Stop updates on one member, from its Resource page: the rest of the source keeps updating.
pub(crate) const STOP_MEMBER_DETAIL: &str = "Only this skill stops updating.";
/// The list of a brought-in plugin's members the person's own Resources kept out.
const KEPT_AS_YOURS: &str = "Kept as yours";

/// Under a plugin Kitling brought in from a harness: how many of its members the person's own
/// Resources of the same name kept out, "2 kept as yours".
pub(crate) fn kept_line(count: usize) -> String {
    format!("{count} kept as yours")
}

/// Under a plugin Kitling brought in from a harness: the parts it does not bring, which stay
/// with the harness, "Won't come across: hooks, MCP servers".
pub(crate) fn wont_come_across(parts: &[engine::marketplace::NotImported]) -> String {
    let words = parts
        .iter()
        .copied()
        .map(crate::routes::discover::discover_presenters::part_word)
        .collect::<Vec<_>>();
    format!("Won't come across: {}", words.join(", "))
}

/// A source row's accessible description: its status, then its full address.
pub(crate) fn source_row_description(status: &str, identity: &str) -> String {
    format!("{status}. {identity}")
}

/// A Settings → Sources row's words: its title, muted line and accessible name.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SettingsRowText {
    pub(crate) title: String,
    pub(crate) detail: Option<String>,
    /// The list name and the status, so the status is read with the row.
    pub(crate) name: String,
}

/// An up-to-date row is the source's name alone, and only a plugin's marketplace under it: the
/// ✓ and "Up to date" on every row said nothing the page's "Checked …" line doesn't. Any other
/// row keeps its mark and status.
pub(crate) fn settings_row_text(line: &SourceLine) -> SettingsRowText {
    let up_to_date = line.mark == "✓ ";
    let detail = if up_to_date {
        line.detail
            .strip_prefix(line.status.as_str())
            .map(|rest| rest.trim_start_matches(" · ").to_owned())
            .filter(|rest| !rest.is_empty())
    } else {
        Some(line.detail.clone())
    };
    SettingsRowText {
        title: if up_to_date {
            line.name.clone()
        } else {
            line.title.clone()
        },
        detail,
        name: format!("{}, {}", line.name, line.status),
    }
}

/// Where a row's title starts: its small leading icon (14) and the row's gap (12).
const ROW_TEXT_INSET: f32 = 26.;

/// "Remove acme/agent-skills?" or "Remove release-tools?", the Remove confirmation's title
/// (S8b), from the source's list name.
pub(crate) fn remove_title(name: &str) -> String {
    format!("Remove {}?", visible_text(name))
}

/// "Stop updates to release-notes?", the confirmation's title for one member.
pub(crate) fn stop_member_title(name: &str) -> String {
    format!("Stop updates to {}?", visible_text(name))
}

/// The Remove confirmation's detail line, naming what the source brings by kind: "Its 2
/// skills and 1 agent stay, without updates." or "Its skill stays, without updates.".
pub(crate) fn remove_detail(kinds: impl IntoIterator<Item = ResourceKind>) -> String {
    let parts = kind_counts(kinds);
    let total = parts.iter().map(|(count, _)| count).sum::<usize>();
    let things = match parts.as_slice() {
        [] => "resources".to_owned(),
        [(_, only)] => only.clone(),
        [rest @ .., (_, last)] => format!(
            "{} and {last}",
            rest.iter()
                .map(|(_, part)| part.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    };
    let verb = if total == 1 { "stays" } else { "stay" };
    format!("Its {things} {verb}, without updates.")
}

/// A source row's count of what it brings, "3 skills, 1 command", which opens the Library on
/// them; `None` for a source with no member left to show.
pub(crate) fn members_line(kinds: impl IntoIterator<Item = ResourceKind>) -> Option<String> {
    let parts = kind_counts(kinds);
    match parts.as_slice() {
        [] => None,
        // One member alone still reads as a count on a row: "1 skill".
        [(_, only)] if parts.iter().map(|(count, _)| count).sum::<usize>() == 1 => {
            Some(format!("1 {only}"))
        }
        _ => Some(
            parts
                .into_iter()
                .map(|(_, part)| part)
                .collect::<Vec<_>>()
                .join(", "),
        ),
    }
}

/// The count line's accessible name: "Show rust-skills's 3 skills, 1 command in the Library".
pub(crate) fn members_line_label(name: &str, line: &str) -> String {
    format!("Show {line} from {} in the Library", visible_text(name))
}

/// A member Remove can delete with its source, with whether the person edited it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RemovableMember {
    pub(crate) name: String,
    pub(crate) kind: ResourceKind,
    pub(crate) edited: bool,
}

/// How many member names the Remove confirmation lists before "and 3 more".
const LISTED_MEMBERS: usize = 8;

/// The Remove confirmation's detail when it can delete what the source brought: what it
/// brought, by name, with any the person edited marked. "It brought 3 skills and 1 command into
/// your Library and every harness: achievement, coding-guidelines (you edited it), rust-learner
/// and unsafe-checker."
pub(crate) fn remove_members_detail(members: &[RemovableMember]) -> String {
    let parts = kind_counts(members.iter().map(|member| member.kind));
    let things = match parts.as_slice() {
        [(1, only)] if members.len() == 1 => format!("1 {only}"),
        [(_, only)] => only.clone(),
        [rest @ .., (_, last)] => format!(
            "{} and {last}",
            rest.iter()
                .map(|(_, part)| part.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
        [] => "nothing".to_owned(),
    };
    let mut names = members
        .iter()
        .take(LISTED_MEMBERS)
        .map(|member| {
            let name = visible_text(&member.name);
            if member.edited {
                format!("{name} (you edited it)")
            } else {
                name
            }
        })
        .collect::<Vec<_>>();
    let more = members.len().saturating_sub(LISTED_MEMBERS);
    if more > 0 {
        names.push(format!("{more} more"));
    }
    let listed = match names.as_slice() {
        [] => String::new(),
        [only] => only.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    };
    format!("It brought {things} into your Library and every harness: {listed}.")
}

/// The Remove confirmation's button that keeps what the source brought: today's Remove.
pub(crate) const fn keep_members_label(count: usize) -> &'static str {
    if count == 1 {
        "Keep it, stop updates"
    } else {
        "Keep them, stop updates"
    }
}

/// The Remove confirmation's button that deletes what the source brought, everywhere.
pub(crate) fn delete_members_label(count: usize) -> String {
    if count == 1 {
        "Delete it everywhere".to_owned()
    } else {
        format!("Delete {count} everywhere")
    }
}

/// `kinds` counted, in the Library's kind order: (count, "2 skills") or (1, "skill") while it
/// is the only member.
fn kind_counts(kinds: impl IntoIterator<Item = ResourceKind>) -> Vec<(usize, String)> {
    let mut counts = [0_usize; 4];
    for kind in kinds {
        counts[kind_index(kind)] += 1;
    }
    let total: usize = counts.iter().sum();
    let nouns = [
        ("skill", "skills"),
        ("agent", "agents"),
        ("command", "commands"),
        ("instruction", "instructions"),
    ];
    counts
        .iter()
        .zip(nouns)
        .filter(|(count, _)| **count > 0)
        .map(|(&count, (one, many))| {
            let part = match (total, count) {
                (1, _) => one.to_owned(),
                (_, 1) => format!("1 {one}"),
                (_, count) => format!("{count} {many}"),
            };
            (count, part)
        })
        .collect()
}

/// The one fix a row shows inline: Try again for a source the last check could not reach or
/// found unavailable, Open marketplace for a moved plugin. Applying an update and changing a
/// source folder live on the Resource page.
pub(crate) fn row_fix(line: &SourceLine) -> Option<SourceAction> {
    line.action.filter(|action| {
        matches!(
            action,
            SourceAction::TryAgain | SourceAction::OpenMarketplace
        )
    })
}

/// What a row's spinner says to `VoiceOver` while its fix runs: "Opening marketplace". The
/// button keeps its label, so the row never changes width.
pub(crate) const fn row_fix_busy_label(action: SourceAction) -> &'static str {
    match action {
        SourceAction::OpenMarketplace => OPENING_MARKETPLACE,
        action => action.label(),
    }
}

/// A row's menu: Check now, Pause or Resume updates, and Remove. A row's fix is never here.
pub(crate) const fn source_menu_items(paused: bool) -> [&'static str; 3] {
    [
        CHECK_NOW,
        if paused {
            RESUME_UPDATES
        } else {
            PAUSE_UPDATES
        },
        REMOVE_ELLIPSIS,
    ]
}

/// The inline line of an action on a source that changed nothing.
pub(crate) const fn action_failed_line(action: SourceActionFailure) -> &'static str {
    match action {
        SourceActionFailure::StopUpdates => "Couldn't stop updates",
        SourceActionFailure::Remove => "Couldn't remove",
        SourceActionFailure::Pause => "Couldn't pause updates",
        SourceActionFailure::Resume => "Couldn't resume updates",
        SourceActionFailure::OpenMarketplace => "Couldn't open the marketplace",
        SourceActionFailure::ChangeFolder => "Couldn't change the folder",
        SourceActionFailure::Update => "Couldn't update. Nothing changed.",
        SourceActionFailure::AddNewMembers => "Couldn't add the new skills. Nothing changed.",
        SourceActionFailure::SkipNewMembers => "Couldn't skip the new skills",
    }
}

/// The Sources settings page.
/// What a Sources row asks of the shell: show a source's members in the Library.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SourcesEvent {
    ShowMembers(SourceFilter),
}

pub(crate) struct SourcesSettingsView {
    library: Entity<LibrarySessionController>,
    /// The Resources route, whose Delete sheet Remove › Delete N everywhere opens.
    resource_route: WeakEntity<ResourceRoute>,
    sources: Entity<SourcesState>,
    /// What each plugin Kitling brought in from a harness left out.
    plugins: Entity<HarnessPlugins>,
    github: Entity<GitHubSession>,
    /// The brought-in plugins whose kept names are listed, by Show details.
    kept_open: Vec<domain::identifiers::UpstreamSourceId>,
    /// Whether the window-bound GitHub subscriptions are in place (made on first render).
    watching: bool,
    /// The changes in flight the rows last showed, so only new ones redraw them.
    pending_seen: Arc<desktop_app::pending_changes::PendingResources>,
    subscriptions: Vec<Subscription>,
}

impl gpui::EventEmitter<SourcesEvent> for SourcesSettingsView {}

impl SourcesSettingsView {
    pub(crate) fn new(
        library: Entity<LibrarySessionController>,
        resource_route: WeakEntity<ResourceRoute>,
        cx: &mut Context<Self>,
    ) -> Self {
        let sources = library.read(cx).sources().clone();
        let plugins = library.read(cx).harness_plugins().clone();
        let requests = library.read(cx).requests().clone();
        let github = GitHubSession::shared(cx);
        let library_route = library.read(cx).library_route().clone();
        let observe = vec![
            cx.observe(&sources, |_, _, cx| cx.notify()),
            cx.observe(&plugins, |_, _, cx| cx.notify()),
            // Suggested sources are listed until answered.
            cx.observe(&requests, |_, _, cx| cx.notify()),
            cx.observe(&github, |_, _, cx| cx.notify()),
            // A Delete in flight leaves its members' sources from the click.
            cx.observe(&library_route, |view, route, cx| {
                let pending = route.read(cx).pending_changes();
                if !Arc::ptr_eq(&view.pending_seen, pending) {
                    view.pending_seen = Arc::clone(pending);
                    cx.notify();
                }
            }),
        ];
        Self {
            library,
            resource_route,
            sources,
            plugins,
            github,
            kept_open: Vec::new(),
            watching: false,
            pending_seen: Arc::default(),
            subscriptions: observe,
        }
    }

    /// On first render: look through the organizations again (when connected), and again on
    /// coming back from choosing organizations on GitHub.
    fn watch_github(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.watching, true) {
            return;
        }
        self.subscriptions
            .push(github_connection::watch_window(&self.github, window, cx));
    }

    /// The GitHub row: where the connection stands and its next step; connected, a menu with
    /// Choose organizations and Disconnect. `None` in a build without a GitHub App.
    fn github_row(&self, cx: &Context<Self>) -> Option<gpui::AnyElement> {
        let state = self.github.read(cx).state();
        let line = github_line(state, Place::Settings, 0)?;
        let connected = matches!(state, GitHubState::Connected(_));
        let session = self.github.clone();
        let trailing = gpui_component::h_flex()
            .gap_2()
            .items_center()
            .when(line.busy, |this| {
                this.child(busy_indicator(
                    "github-row-busy",
                    line.status.clone(),
                    Spinner::new().xsmall(),
                ))
            })
            .when_some(line.code.as_deref(), |this, code| {
                this.child(code_chip(code, cx))
            })
            .children(github_connection::action_buttons(
                &line,
                &session,
                ["settings-github-cancel", "settings-github-action"],
            ))
            .when(connected, |this| this.child(github_menu(&session, cx)));
        Some(
            settings_row_with_leading(
                "settings-github",
                line.title.clone(),
                Some(SharedString::from(line.status)),
                Icon::empty().path(GITHUB_ICON_PATH).small(),
                trailing,
                cx,
            )
            .into_any_element(),
        )
    }

    /// A row's menu ([`source_menu_items`]).
    fn source_menu(
        &self,
        index: usize,
        status: &engine::upstream::UpstreamSourceStatus,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let paused = status.paused();
        let [check_now, pause_or_resume, remove_label] = source_menu_items(paused);
        let source_id = status.source.id.clone();
        let library = self.library.clone();
        let resource_route = self.resource_route.clone();
        toolbar_button(("source-menu", index), cx)
            .icon(IconName::Ellipsis)
            .tooltip("Source actions")
            .accessibility_label(format!("Actions for {}", list_name(&status.source.kind)))
            .dropdown_menu(move |menu, _, _| {
                let check = (library.clone(), source_id.clone());
                let pause = (library.clone(), source_id.clone());
                let remove = (library.clone(), source_id.clone(), resource_route.clone());
                menu.item(PopupMenuItem::new(check_now).on_click(move |_, _, cx| {
                    check.0.update(cx, |library, cx| {
                        library.check_sources(Some(check.1.clone()), cx);
                    });
                }))
                .item(
                    PopupMenuItem::new(pause_or_resume).on_click(move |_, _, cx| {
                        pause.0.update(cx, |library, cx| {
                            library.set_source_paused(pause.1.clone(), !paused, cx);
                        });
                    }),
                )
                .item(
                    PopupMenuItem::new(remove_label).on_click(move |_, window, cx| {
                        let resource_route = remove.2.clone();
                        remove.0.update(cx, |library, cx| {
                            library.confirm_remove_source(
                                &remove.1,
                                move |members, window, cx| {
                                    let _ = resource_route.update(cx, |route, cx| {
                                        route.request_source_deletion(members, window, cx);
                                    });
                                },
                                window,
                                cx,
                            );
                        });
                    }),
                )
            })
    }

    /// A row's inline fix (Try again or Open marketplace), inert while it runs.
    fn fix_button(
        &self,
        index: usize,
        status: &engine::upstream::UpstreamSourceStatus,
        fix: SourceAction,
        busy: bool,
    ) -> impl IntoElement {
        let source_id = status.source.id.clone();
        let library = self.library.clone();
        let name = list_name(&status.source.kind);
        app_button(("source-row-fix", index), ButtonRole::Neutral)
            .label(fix.label())
            .accessibility_label(format!("{} {}", fix.label(), visible_text(&name)))
            // A check shows its own spinner on the row; Open marketplace shows it here.
            .loading(busy && fix == SourceAction::OpenMarketplace)
            .disabled(busy)
            .on_click(move |_, window, cx| {
                library.update(cx, |library, cx| match fix {
                    SourceAction::OpenMarketplace => {
                        library.open_source_marketplace(&source_id, window, cx);
                    }
                    _ => library.check_sources(Some(source_id.clone()), cx),
                });
            })
    }

    /// Add and Skip on a source's new skills ("2 new skills in acme/team-plugins"), inert
    /// while either runs.
    fn new_members_buttons(
        &self,
        index: usize,
        status: &engine::upstream::UpstreamSourceStatus,
        line_status: &str,
        busy: bool,
    ) -> gpui::AnyElement {
        use crate::routes::library::source_presenters::new_members_action_label;
        let button = |action: SourceAction, role: ButtonRole, position: usize| {
            let source_id = status.source.id.clone();
            let library = self.library.clone();
            app_button(("source-row-new", index * 2 + position), role)
                .label(action.label())
                .accessibility_label(new_members_action_label(action, line_status))
                .disabled(busy)
                .on_click(move |_, _, cx| {
                    library.update(cx, |library, cx| {
                        if action == SourceAction::AddNewMembers {
                            library.add_new_members(&source_id, cx);
                        } else {
                            library.skip_new_members(&source_id, cx);
                        }
                    });
                })
        };
        gpui_component::h_flex()
            .gap_2()
            .child(button(SourceAction::SkipNewMembers, ButtonRole::Neutral, 1))
            .child(button(SourceAction::AddNewMembers, ButtonRole::Primary, 0))
            .into_any_element()
    }

    /// What the plugin `status` follows, brought in from a harness, left out, under its row:
    /// "2 kept as yours" with Show details naming each, and "Won't come across: hooks, MCP
    /// servers". Nothing for any other source, or one that left nothing out.
    fn plugin_lines(
        &self,
        index: usize,
        status: &engine::upstream::UpstreamSourceStatus,
        cx: &Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        let Some(source) = self.plugins.read(cx).source(&status.source.id) else {
            return Vec::new();
        };
        let mut lines = Vec::new();
        if !source.kept.is_empty() {
            let open = self.kept_open.contains(&status.source.id);
            let toggled = status.source.id.clone();
            let names = v_flex()
                .id(("source-row-kept-names", index))
                .test_support()
                .role(Role::List)
                .aria_label(KEPT_AS_YOURS)
                .gap_1()
                .pl(px(ROW_TEXT_INSET))
                .children(source.kept.iter().enumerate().map(|(name_index, name)| {
                    let name = visible_text(name);
                    muted_line(
                        ("source-row-kept-name", index * 1000 + name_index),
                        name,
                        cx,
                    )
                    .role(Role::ListItem)
                }));
            lines.push(
                gpui_component::collapsible::Collapsible::new()
                    .open(open)
                    .gap(px(4.))
                    .child(
                        gpui_component::h_flex()
                            .flex_wrap()
                            .gap_x_2()
                            .items_center()
                            .pl(px(ROW_TEXT_INSET))
                            .child(muted_line(
                                ("source-row-kept", index),
                                kept_line(source.kept.len()),
                                cx,
                            ))
                            .child(
                                gpui_component::button::Button::new((
                                    "source-row-kept-details",
                                    index,
                                ))
                                .link()
                                .xsmall()
                                .label(if open { "Hide details" } else { "Show details" })
                                .aria_expanded(open)
                                .on_click(cx.listener(
                                    move |view, _, _, cx| {
                                        if let Some(at) =
                                            view.kept_open.iter().position(|id| *id == toggled)
                                        {
                                            view.kept_open.remove(at);
                                        } else {
                                            view.kept_open.push(toggled.clone());
                                        }
                                        cx.notify();
                                    },
                                )),
                            ),
                    )
                    .content(names)
                    .into_any_element(),
            );
        }
        if !source.not_imported.is_empty() {
            lines.push(
                muted_line(
                    ("source-row-not-imported", index),
                    wont_come_across(&source.not_imported),
                    cx,
                )
                .pl(px(ROW_TEXT_INSET))
                .into_any_element(),
            );
        }
        lines
    }

    /// A row's count of what its source brings, "3 skills, 1 command", which opens the
    /// Library on them. Nothing for a source with no member left.
    fn members_link(
        index: usize,
        status: &engine::upstream::UpstreamSourceStatus,
        cx: &Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let line = members_line(status.members.iter().filter_map(|member| member.kind))?;
        let name = list_name(&status.source.kind);
        let filter = SourceFilter {
            source_id: status.source.id.clone(),
            name: name.clone(),
        };
        Some(
            gpui_component::h_flex()
                .pl(px(ROW_TEXT_INSET))
                .child(
                    gpui_component::button::Button::new(("source-row-members", index))
                        .link()
                        .xsmall()
                        .label(line.clone())
                        .accessibility_label(members_line_label(&name, &line))
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.emit(SourcesEvent::ShowMembers(filter.clone()));
                        })),
                )
                .into_any_element(),
        )
    }

    fn rows(&self, cx: &Context<Self>) -> Vec<gpui::AnyElement> {
        let sources = self.sources.read(cx);
        let now = chrono::Utc::now().timestamp_millis();
        // A Delete in flight shows from the click: its members leave their sources' counts, and
        // a source whose last member goes leaves with it.
        let shown = self.shown_sources(cx);
        shown
            .iter()
            .filter(|status| listed_in_settings(status))
            .enumerate()
            .map(|(index, status)| {
                let line = source_line(&status.source.kind, &sources.condition_of(status), now);
                let checking = sources.shows_checking(&status.source.id);
                let opening = sources.is_opening_marketplace(&status.source.id);
                let text = settings_row_text(&line);
                let identity: SharedString = visible_text(&status.identity).into();
                let menu = self.source_menu(index, status, cx);
                let fix = row_fix(&line);
                let busy = if opening {
                    fix.map(row_fix_busy_label)
                } else {
                    checking.then_some(CHECKING)
                };
                let fix = fix.map(|fix| self.fix_button(index, status, fix, opening || checking));
                let new_members = (line.action == Some(SourceAction::AddNewMembers)).then(|| {
                    self.new_members_buttons(
                        index,
                        status,
                        &line.status,
                        sources.is_updating(&status.source.id) || checking,
                    )
                });
                let failed = sources.action_failed_for(&status.source.id);
                let plugin_lines = self.plugin_lines(index, status, cx);
                let members_link = Self::members_link(index, status, cx);
                v_flex()
                    .id(("source-row-group", index))
                    .tooltip(move |window, cx| Tooltip::new(identity.clone()).build(window, cx))
                    .child(
                        settings_row_with_leading(
                            ("source-row", index),
                            text.title,
                            text.detail.map(SharedString::from),
                            Icon::new(IconName::Globe).small(),
                            gpui_component::h_flex()
                                .gap_2()
                                .when_some(busy, |this, busy| {
                                    this.child(busy_indicator(
                                        ("source-row-busy", index),
                                        busy,
                                        Spinner::new().xsmall(),
                                    ))
                                })
                                .children(fix)
                                .children(new_members)
                                .child(menu),
                            cx,
                        )
                        .test_support()
                        // Named without the title's mark (✓, ⚑, ‖), with the status it
                        // stands for, so the status is read with the row.
                        .aria_label(SharedString::from(text.name))
                        // The full address reaches VoiceOver too, not only the tooltip.
                        .aria_description(SharedString::from(source_row_description(
                            &line.detail,
                            &visible_text(&status.identity),
                        ))),
                    )
                    .children(members_link)
                    .children(plugin_lines)
                    .when_some(failed, |this, failed| {
                        let text = action_failed_line(failed);
                        this.child(
                            muted_line(("source-row-failed", index), text, cx)
                                .role(Role::Status)
                                // Lines up with the row's title, past its small icon and gap.
                                .pl(px(ROW_TEXT_INSET)),
                        )
                    })
                    .into_any_element()
            })
            .collect()
    }
}

/// The connected GitHub row's menu: Choose organizations, and Disconnect after asking.
/// Add from Git, as File > Add from Git does.
fn add_from_git_button() -> gpui::AnyElement {
    app_button("sources-add-from-git", ButtonRole::Neutral)
        .label(ADD_TITLE)
        .on_click(|_, window, cx| {
            window.dispatch_action(Box::new(AddFromGit), cx);
        })
        .into_any_element()
}

fn github_menu(
    session: &Entity<GitHubSession>,
    cx: &Context<SourcesSettingsView>,
) -> impl IntoElement {
    let session = session.clone();
    toolbar_button("settings-github-menu", cx)
        .icon(IconName::Ellipsis)
        .tooltip("GitHub actions")
        .accessibility_label("Actions for GitHub")
        .dropdown_menu(move |menu, _, _| {
            let choose = session.clone();
            let disconnect = session.clone();
            menu.item(
                PopupMenuItem::new(format!("{CHOOSE_ORGANIZATIONS}…")).on_click(move |_, _, cx| {
                    perform(GitHubAction::ChooseOrganizations, &choose, cx);
                }),
            )
            .item(
                PopupMenuItem::new(format!("{DISCONNECT}…")).on_click(move |_, window, cx| {
                    confirm_disconnect(&disconnect, window, cx);
                }),
            )
        })
}

/// Asks before disconnecting. Kitling can only forget its tokens; the grant is revoked on
/// GitHub, so the second button also opens that page.
fn confirm_disconnect(session: &Entity<GitHubSession>, window: &mut Window, cx: &mut gpui::App) {
    let answer = window.prompt(
        gpui::PromptLevel::Warning,
        DISCONNECT_TITLE,
        Some(DISCONNECT_DETAIL),
        &[
            gpui::PromptButton::cancel("Cancel"),
            gpui::PromptButton::ok(DISCONNECT),
            gpui::PromptButton::new(DISCONNECT_AND_REVOKE),
        ],
        cx,
    );
    let session = session.clone();
    window
        .spawn(cx, async move |cx| {
            let choice = answer.await;
            if !matches!(choice, Ok(1 | 2)) {
                return;
            }
            session.update(cx, |session, cx| {
                session.disconnect(cx);
                if choice == Ok(2) {
                    session.open_authorized_apps();
                }
            });
        })
        .detach();
}

impl SourcesSettingsView {
    /// "Couldn't read sources" with Retry.
    fn read_failed(&self, cx: &Context<Self>) -> gpui::AnyElement {
        let library = self.library.clone();
        gpui_component::h_flex()
            .id("sources-failed")
            .gap_2()
            .items_center()
            .role(Role::Status)
            .aria_label(COULDNT_READ)
            .child(muted_line("sources-failed-text", COULDNT_READ, cx))
            .child(
                app_button("sources-retry", ButtonRole::Neutral)
                    .label(RETRY)
                    .on_click(move |_, _, cx| {
                        library.update(cx, |library, cx| library.retry_sources(cx));
                    }),
            )
            .into_any_element()
    }

    /// "Couldn't check" with Retry, which checks every source again; the list stays.
    fn check_failed(&self, cx: &Context<Self>) -> gpui::AnyElement {
        let library = self.library.clone();
        gpui_component::h_flex()
            .id("sources-check-failed")
            .gap_2()
            .items_center()
            .role(Role::Status)
            .aria_label(COULDNT_CHECK)
            .child(muted_line("sources-check-failed-text", COULDNT_CHECK, cx))
            .child(
                app_button("sources-check-retry", ButtonRole::Neutral)
                    .label(RETRY)
                    .on_click(move |_, _, cx| {
                        library.update(cx, |library, cx| library.check_sources(None, cx));
                    }),
            )
            .into_any_element()
    }
}

impl SourcesSettingsView {
    /// The Library's sources with the changes to Resources in flight overlaid.
    fn shown_sources<'a>(&self, cx: &'a App) -> std::borrow::Cow<'a, [UpstreamSourceStatus]> {
        crate::routes::library::pending_projection::project_sources(
            self.sources.read(cx).statuses(),
            self.library
                .read(cx)
                .library_route()
                .read(cx)
                .pending_changes(),
        )
    }

    /// "Checked 5m ago": when a check last reached any listed source, said once for the page
    /// rather than on every row.
    fn last_checked(&self, cx: &Context<Self>) -> Option<String> {
        let newest = self
            .shown_sources(cx)
            .iter()
            .filter(|status| listed_in_settings(status))
            .filter_map(|status| status.last_check.as_ref())
            .map(|check| check.checked_at_ms)
            .filter(|checked_at_ms| *checked_at_ms > 0)
            .max()?;
        Some(checked_ago(newest, chrono::Utc::now().timestamp_millis()))
    }
}

impl Render for SourcesSettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.watch_github(window, cx);
        let github = self.github_row(cx);
        let switch = SettingRow::new("update-automatically", UPDATE_AUTOMATICALLY)
            .description(UPDATE_AUTOMATICALLY_DETAIL)
            .field(
                Switch::new("update-automatically-switch")
                    .checked(update_automatically(cx))
                    .accessibility_label(UPDATE_AUTOMATICALLY)
                    .on_click(cx.listener(|_, enabled: &bool, _, cx| {
                        set_update_automatically(*enabled, cx);
                        cx.notify();
                    })),
            );
        let rows = self.rows(cx);
        let load = self.sources.read(cx).load();
        let list = match load {
            SourcesLoad::NotLoaded => v_flex()
                .id("sources-loading")
                .role(Role::Status)
                .aria_label(LOADING_SOURCES)
                .gap_2()
                .children((0..2).map(|_| Skeleton::new().h(px(40.))))
                .into_any_element(),
            SourcesLoad::Failed if rows.is_empty() => self.read_failed(cx),
            // A refresh that fails keeps the rows already shown, with Retry under them.
            SourcesLoad::Failed => v_flex()
                .gap_3()
                .children(rows)
                .child(self.read_failed(cx))
                .into_any_element(),
            _ if rows.is_empty() => gpui_component::h_flex()
                .id("sources-empty")
                .gap_2()
                .items_center()
                .child(div().child(muted_line("sources-empty-text", NO_SOURCES, cx)))
                .child(add_from_git_button())
                .into_any_element(),
            // Another source can always be added under the ones listed.
            SourcesLoad::Ready => v_flex()
                .gap_3()
                .children(rows)
                .child(gpui_component::h_flex().child(add_from_git_button()))
                .into_any_element(),
        };
        let check_failed = self.sources.read(cx).check_failed();
        v_flex()
            .id("sources-settings")
            .gap_4()
            // The page heading already says "Sources", so this group has no title of its own.
            .child(settings_group("settings-section-daily-checks").child(switch))
            .when_some(github, |this, github| {
                this.child(settings_group("settings-section-github").child(github))
            })
            .children(super::request_rows::request_rows(
                super::request_rows::RequestList::Sources,
                &self.library,
                cx,
            ))
            .child(
                settings_group("settings-section-source-list")
                    .when_some(self.last_checked(cx), |this, checked| {
                        this.child(muted_line("sources-checked", checked, cx))
                    })
                    .child(list)
                    .when(check_failed, |this| this.child(self.check_failed(cx))),
            )
    }
}

#[cfg(test)]
mod tests {
    /// The full address is in the row's accessible description, so the keyboard and `VoiceOver`
    /// reach it without the tooltip.
    /// Remove and Stop updates say what they do, in the design's words and at most eight words
    /// a line; a failed action has its own line.
    #[test]
    fn confirmations_say_what_goes() {
        use super::*;
        assert_eq!(
            remove_title("acme/agent-skills"),
            "Remove acme/agent-skills?"
        );
        assert_eq!(
            remove_title("release-tools"),
            "Remove release-tools?",
            "a plugin is removed by its name"
        );
        assert_eq!(
            stop_member_title("release-notes"),
            "Stop updates to release-notes?"
        );
        for line in [
            STOP_MEMBER_DETAIL,
            action_failed_line(SourceActionFailure::StopUpdates),
            action_failed_line(SourceActionFailure::Remove),
            action_failed_line(SourceActionFailure::Pause),
            action_failed_line(SourceActionFailure::Resume),
            action_failed_line(SourceActionFailure::OpenMarketplace),
            action_failed_line(SourceActionFailure::ChangeFolder),
        ] {
            assert!(line.split_whitespace().count() <= 8, "{line}");
        }
    }

    /// Remove names what the source brings, counted by kind in plain English.
    #[test]
    fn remove_names_what_the_source_brings() {
        use super::remove_detail;
        use domain::resource::ResourceKind::{Agent, Command, Instruction, Skill};
        assert_eq!(remove_detail([Skill]), "Its skill stays, without updates.");
        assert_eq!(
            remove_detail([Command, Command, Command]),
            "Its 3 commands stay, without updates."
        );
        assert_eq!(
            remove_detail([Agent, Skill, Skill]),
            "Its 2 skills and 1 agent stay, without updates."
        );
        assert_eq!(
            remove_detail([Instruction, Command, Skill, Agent, Skill]),
            "Its 2 skills, 1 agent, 1 command and 1 instruction stay, without updates."
        );
    }

    /// A row counts what its source brings, and Remove names each of them, marks the edited
    /// ones, and says what each button does.
    #[test]
    fn a_source_counts_and_names_what_it_brings() {
        use super::*;
        use domain::resource::ResourceKind::{Agent, Command, Skill};
        assert_eq!(members_line([Skill]).as_deref(), Some("1 skill"));
        assert_eq!(
            members_line([Skill, Command, Skill, Skill]).as_deref(),
            Some("3 skills, 1 command")
        );
        assert_eq!(members_line([]), None);
        assert_eq!(
            members_line_label("rust-skills", "3 skills, 1 command"),
            "Show 3 skills, 1 command from rust-skills in the Library"
        );
        let member = |name: &str, kind, edited| RemovableMember {
            name: name.to_owned(),
            kind,
            edited,
        };
        assert_eq!(
            remove_members_detail(&[
                member("achievement", Command, false),
                member("coding-guidelines", Skill, true),
                member("rust-learner", Skill, false),
                member("unsafe-checker", Skill, false),
            ]),
            "It brought 3 skills and 1 command into your Library and every harness: \
             achievement, coding-guidelines (you edited it), rust-learner and unsafe-checker."
        );
        assert_eq!(
            remove_members_detail(&[member("release", Agent, false)]),
            "It brought 1 agent into your Library and every harness: release."
        );
        let many = (0..10)
            .map(|index| member(&format!("skill-{index}"), Skill, false))
            .collect::<Vec<_>>();
        assert!(
            remove_members_detail(&many).ends_with("skill-6, skill-7 and 2 more."),
            "{}",
            remove_members_detail(&many)
        );
        assert_eq!(keep_members_label(1), "Keep it, stop updates");
        assert_eq!(keep_members_label(4), "Keep them, stop updates");
        assert_eq!(delete_members_label(1), "Delete it everywhere");
        assert_eq!(delete_members_label(4), "Delete 4 everywhere");
    }

    /// A moved plugin's one fix, Open marketplace, sits on its row (its spinner says "Opening
    /// marketplace" while the catalog is read), and the row's menu never repeats it.
    #[test]
    fn a_moved_plugin_opens_its_marketplace_from_the_row() {
        use super::*;
        use crate::routes::library::source_presenters::OPEN_MARKETPLACE;
        use crate::routes::library::sources_state::SourceCondition;
        use domain::upstream::{ProposedSource, UpstreamName, UpstreamSourceKind};
        let source = |url: &str| {
            ProposedSource::parse(url, None, None).unwrap_or_else(|error| panic!("{error}"))
        };
        let plugin = UpstreamSourceKind::Marketplace {
            catalog: source("https://github.com/acme/plugins"),
            plugin: UpstreamName::parse("release-tools").unwrap_or_else(|error| panic!("{error}")),
            location: source("https://github.com/acme/plugins"),
            definition: None,
        };
        let moved = source_line(
            &plugin,
            &SourceCondition::Moved {
                to: "github.com/other/tools".into(),
            },
            0,
        );
        assert_eq!(row_fix(&moved), Some(SourceAction::OpenMarketplace));
        assert_eq!(SourceAction::OpenMarketplace.label(), OPEN_MARKETPLACE);
        assert_eq!(
            row_fix_busy_label(SourceAction::OpenMarketplace),
            OPENING_MARKETPLACE
        );
        for condition in [SourceCondition::UpToDate, SourceCondition::UpdateAvailable] {
            assert_eq!(row_fix(&source_line(&plugin, &condition, 0)), None);
        }
        for condition in [
            SourceCondition::Unavailable,
            SourceCondition::Offline { checked_at_ms: 0 },
        ] {
            assert_eq!(
                row_fix(&source_line(&plugin, &condition, 0)),
                Some(SourceAction::TryAgain),
                "an unavailable source is tried again from its row"
            );
        }
        for paused in [false, true] {
            assert!(!source_menu_items(paused).contains(&OPEN_MARKETPLACE));
        }
        assert_eq!(
            source_menu_items(false),
            [CHECK_NOW, PAUSE_UPDATES, REMOVE_ELLIPSIS]
        );
        assert_eq!(
            source_menu_items(true),
            [CHECK_NOW, RESUME_UPDATES, REMOVE_ELLIPSIS]
        );
    }

    /// The page heading names the page; no group under it repeats "Sources".
    #[gpui::test]
    fn the_page_title_is_not_repeated_as_a_group_title(cx: &mut gpui::TestAppContext) {
        use super::*;
        cx.update(gpui_component::init);
        let (_, cx) = cx.add_window_view(|window, cx| {
            let library = LibrarySessionController::unattached(window, cx);
            SourcesSettingsView::new(library, WeakEntity::new_invalid(), cx)
        });
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            desktop_ui::rendered_node(window, "update-automatically");
            let repeated = gpui_base::test_support::snapshots(window)
                .into_iter()
                .filter(|node| node.label() == Some("Sources"))
                .map(|node| node.path().to_vec())
                .collect::<Vec<_>>();
            assert!(repeated.is_empty(), "repeats the page title: {repeated:?}");
        });
    }

    /// An unavailable source shows its status and Try again on its own row, named for
    /// `VoiceOver`.
    #[gpui::test]
    fn an_unavailable_source_has_try_again_on_its_row(cx: &mut gpui::TestAppContext) {
        use super::*;
        use crate::routes::library::sources_state::tests::{check, status};
        cx.update(gpui_component::init);
        let (view, cx) = cx.add_window_view(|window, cx| {
            let library = LibrarySessionController::unattached(window, cx);
            SourcesSettingsView::new(library, WeakEntity::new_invalid(), cx)
        });
        let sources = view.read_with(cx, |view, _| view.sources.clone());
        sources.update(cx, |sources, cx| {
            sources.receive(
                Ok(vec![status(Some(check(
                    None,
                    Some(engine::upstream::UpdateCheckErrorKind::Unavailable),
                )))]),
                cx,
            );
        });
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let fix = desktop_ui::rendered_node(window, ("source-row-fix", 0_usize));
            assert_eq!(fix.label(), Some("Try again acme/skills"));
            assert_eq!(fix.role(), Some(gpui::Role::Button));
            let row = desktop_ui::rendered_node(window, ("source-row", 0_usize));
            assert_eq!(
                row.label(),
                Some("acme/skills, Unavailable"),
                "the row is named without its ⚑ mark, with its status"
            );
        });
    }

    /// A row counts what its source brings; the count opens the Library filtered to them.
    #[gpui::test]
    fn a_rows_count_opens_its_members_in_the_library(cx: &mut gpui::TestAppContext) {
        use super::*;
        use crate::routes::library::sources_state::tests::status;
        cx.update(gpui_component::init);
        let (view, cx) = cx.add_window_view(|window, cx| {
            let library = LibrarySessionController::unattached(window, cx);
            SourcesSettingsView::new(library, WeakEntity::new_invalid(), cx)
        });
        let shown = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let seen = shown.clone();
        let _subscription = cx.update(|_, cx| {
            cx.subscribe(&view, move |_, event: &SourcesEvent, _| {
                seen.borrow_mut().push(event.clone());
            })
        });
        let sources = view.read_with(cx, |view, _| view.sources.clone());
        sources.update(cx, |sources, cx| {
            sources.receive(Ok(vec![status(None)]), cx);
        });
        let bounds = cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let link = desktop_ui::rendered_node(window, ("source-row-members", 0_usize));
            assert_eq!(link.role(), Some(gpui::Role::Link));
            assert_eq!(
                link.label(),
                Some("Show 1 skill from acme/skills in the Library")
            );
            link.bounds()
        });
        cx.simulate_click(bounds.center(), gpui::Modifiers::default());
        assert_eq!(
            shown.borrow().as_slice(),
            [SourcesEvent::ShowMembers(SourceFilter {
                source_id: desktop_app::test_id("source-1"),
                name: "acme/skills".to_owned(),
            })]
        );
    }

    #[test]
    fn a_row_describes_its_full_address() {
        assert_eq!(
            super::source_row_description("Up to date", "github.com/acme/skills/notes"),
            "Up to date. github.com/acme/skills/notes"
        );
    }

    /// An up-to-date row is the source's name alone: no ✓, and no "Up to date" under it,
    /// which every such row would repeat; its accessible name still says the status. A plugin
    /// keeps its marketplace. A row that needs something keeps its mark and status.
    #[test]
    fn an_up_to_date_row_shows_only_its_name() {
        use super::*;
        use crate::routes::library::sources_state::SourceCondition;
        use domain::upstream::{ProposedSource, UpstreamName, UpstreamSourceKind};
        let source = |url: &str| {
            ProposedSource::parse(url, None, None).unwrap_or_else(|error| panic!("{error}"))
        };
        let plugin = UpstreamSourceKind::Marketplace {
            catalog: source("https://github.com/acme/plugins"),
            plugin: UpstreamName::parse("release-tools").unwrap_or_else(|error| panic!("{error}")),
            location: source("https://github.com/acme/plugins"),
            definition: None,
        };
        let up_to_date = settings_row_text(&source_line(&plugin, &SourceCondition::UpToDate, 0));
        assert_eq!(
            up_to_date,
            SettingsRowText {
                title: "release-tools".to_owned(),
                detail: Some("acme/plugins".to_owned()),
                name: "release-tools, Up to date".to_owned(),
            }
        );
        let unavailable =
            settings_row_text(&source_line(&plugin, &SourceCondition::Unavailable, 0));
        assert_eq!(unavailable.title, "⚑ release-tools");
        assert_eq!(
            unavailable.detail.as_deref(),
            Some("Unavailable · acme/plugins")
        );
        assert_eq!(unavailable.name, "release-tools, Unavailable");
    }
}
