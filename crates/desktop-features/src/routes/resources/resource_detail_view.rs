//! The Resource detail pane: header, description, and the preview or source body, or, while it
//! is open, the version history in their place.
//!
//! The header, the facts strip, and the preview and source bodies are `RenderOnce` pieces in
//! the `header`, `facts`, and `body` child modules; each receives the values it renders.
//!
//! The pane is its own GPUI view. It observes what it renders: inspector-owned presentation
//! state from [`ResourceInspectorView`], the selection from [`Selection`], the detail and edit
//! session from the Resources route, the selected Resource's pending mutation from the Library
//! route, and whether [`VersionHistory`] is open. It reports user intent through
//! [`ResourceDetailEvent`].

use crate::actions::{CancelEditor, LeaveVersionHistory};
use crate::features::retry::load_failed;
use crate::routes::discover::sources::source_folder::SourceTarget;
use crate::routes::discover::sources::source_presenters::{
    SourceLine, detail_source_line, stopped_line,
};
use crate::routes::discover::sources::sources_state::{SourcesLoad, SourcesState};
use crate::routes::library::library_route::LibraryRoute;
use crate::routes::resources::resource_inspector::ResourceInspectorView;
use crate::routes::resources::resource_presenters::{
    InstallationFact, NOT_INSTALLED_ANYWHERE_LABEL, TakenFileChoice, also_loaded_lines,
    available_harnesses, delivery_exception, display_home, follow_banner,
    has_duplicate_leading_title, installation_facts, off_fact, override_file_lines, plugin_lines,
    render_resource_edit_status, resource_detail_not_installed_anywhere, resource_local_path,
    taken_copy_holders, taken_copy_keep_mutations, taken_copy_kinds, taken_copy_lines,
    taken_copy_project, taken_copy_reasons, taken_copy_targets, taken_file_lines,
    taken_file_mutation,
};
use crate::routes::resources::run_with::{RunWith, run_with};
use crate::routes::resources::selection::Selection;
use crate::routes::resources::version_history::VersionHistory;
use body::{DetailSummary, PreviewBody, SourceBody};
use description::ResourceDescriptionSnapshot;
use desktop_app::resource_edit_session::{ResourceEditSession, ResourceEditStatus};
use desktop_app::resource_inspector_session::ResourceInspectorSession;
use desktop_ui::primitives::button::icon_button;
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use desktop_ui::primitives::status::{Tone as StatusTone, badge as status_badge};
use desktop_ui::primitives::window_drag::WindowDrag;
use desktop_ui::tokens::{LIBRARY_COMPACT_WIDTH, PAGE_GUTTER, RESOURCE_PANEL_HEADER_HEIGHT};
use domain::resource::{Resource, ResourceKind};
use engine::read_models::{ResourceDetail, ShownFiles};
use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, Role, SharedString, Subscription, WeakEntity,
    Window, div, prelude::*, px,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{ActiveTheme as _, Disableable as _, IconName, h_flex, input::InputState};
use header::{DetailActions, DetailHeader, EditState, FollowedSource, SaveState};
use std::collections::BTreeSet;
use std::sync::Arc;

/// The pane's error state when a Resource's first read failed.
const DETAIL_LOAD_FAILED: &str = "Couldn’t open this resource";

/// User intent from the detail pane that the Resources route applies to the edit session and
/// deletion, or reports to the shell for closing the details, which navigation history records.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ResourceDetailEvent {
    Close,
    RetryDetail,
    SetModelInvocation(bool),
    Delete,
    /// The header's Save while editing: make the edit a version and return to reading.
    SaveEdit,
    /// The header's Cancel while editing: drop what changed and return to reading.
    CancelEdit,
    /// The installed-nowhere line's Choose harnesses: open Settings on Harnesses, since every
    /// enabled harness gets every Resource.
    SetUpHarnesses,
    /// The installed-nowhere line's Finish setup, before Setup is confirmed: open Setup.
    FinishSetup,
    /// The Versions fact, or its menu's Show full history.
    ShowVersionHistory,
    /// The Versions menu opened: its published versions are read.
    OpenVersionMenu,
    /// A version chosen in the Versions menu: the Resource switches to it.
    ChooseVersion(domain::identifiers::RevisionId),
    /// The delivery exception's View change: the version history on the current version,
    /// which shows what the change did.
    ViewChange,
    /// The follow banner's See changes: the version history with what the waiting update
    /// would change.
    SeeWaitingUpdate,
    /// The damaged banner's Restore files: the current version's saved files replace the
    /// Resource's own.
    RestoreFiles,
    /// The follow banner's Resume updates: the Resource takes its source's updates again.
    ResumeUpdates,
    /// The follow banner's Use update: take the source's version the Resource kept out.
    UseSourceUpdate,
    /// The update-check card's Run check again: the update waits for its check again.
    RunEvalCheckAgain,
    /// The update-check card's See cases: the skill's cases on the Evals page.
    SeeEvalCases,
    /// The version history's back control or Escape: return to the details.
    LeaveVersionHistory,
    /// More actions → Stop updates: stop following the Resource's source.
    StopUpdates,
    /// The source line's Update: apply the offered update.
    UpdateSource,
    /// The source line's Try again.
    CheckForUpdates,
    /// The source line's Change source folder.
    ChangeSourceFolder,
    /// More actions → Show source: the repository's web page.
    ShowSource,
    /// More actions → Show all from <source>: the Library filtered to its members.
    ShowSourceMembers,
    /// The source line's Add on its new skills.
    AddNewMembers,
    /// The source line's Skip on its new skills.
    SkipNewMembers,
    /// More actions → Share: Export a copy, or Add to a marketplace.
    Share,
    /// A Marketplace row's action (or More actions → Update in <name>), by the publication's
    /// position among the Skill's.
    Publication(
        usize,
        crate::routes::resources::publish::publications::PublicationAction,
    ),
    /// More actions → Add eval or Edit eval: the Skill's eval sheet on the Evals page.
    OpenEvalSheet,
    /// The body's "Title appears twice" with Remove one: remove the repeated opening title.
    RemoveDuplicateTitle,
    /// A moved plugin's source line: open Discover on its marketplace to install it again.
    OpenMarketplace,
    /// The request banner's Allow: the tools an agent asked for, or the permissions waiting on
    /// its files.
    AllowRequest,
    /// The request banner's Don't allow.
    DontAllowRequest,
    /// The declined-permissions line's Allow: allow the permissions the Resource was installed
    /// without.
    AllowPermissions,
    /// A deselected Target's Send: let automatic delivery reach it again, by its position in
    /// the detail's excluded Targets.
    IncludeTarget(usize),
    /// A plugin-provided Target's Remove copy, or its Try again: remove Kitling's own copy
    /// there, after asking, by the line's position among the detail's plugin-provided Targets.
    RemovePluginCopy(usize),
    /// A plugin-provided Target's Uninstall plugin, or its Try again: uninstall the plugin from
    /// its harness with the harness's own command, after asking, by the line's position among
    /// the detail's plugin-provided Targets.
    UninstallPlugin(usize),
    /// A taken instruction file's Replace (write this Instruction there) or Keep (leave it and
    /// stop sending this Instruction there), by the line's position among the detail's taken
    /// files.
    TakenFile(usize, TakenFileChoice),
    /// A residual `NameInUse` taken copy's Keep theirs, or an edited copy's Keep mine beside a
    /// plugin: stop sending this Resource to that Target (the file stays).
    KeepTakenCopy(usize),
    /// An edited copy beside a plugin: Move to Trash, after asking, by the line's position
    /// among the detail's taken copies.
    TrashTakenCopy(usize),
    /// A taken copy another Resource holds: Open shows that Resource, by the line's position
    /// among the detail's taken copies.
    OpenTakenCopyHolder(usize),
    /// An edited copy's Show in Finder, by the line's position among the detail's taken
    /// copies.
    ShowTakenCopy(usize),
    /// A link line's Remove link or Replace link with Kitling's copy: removes only that link,
    /// by the line's position among the detail's taken copies.
    RemoveTakenCopyLink(usize),
    /// Review on a harness's different version: shows both and asks which to use, by the line's
    /// position among the detail's taken copies.
    ReviewTakenCopy(usize),
    /// An edited copy in an untrusted Project: Review project opens that Project's page, where
    /// it is trusted, by the line's position among the detail's taken copies.
    ReviewTakenCopyProject(usize),
    /// A tag chip: open that tag's page, by the tag's position among the Resource's tags.
    ShowTag(usize),
    /// The inline tag picker: add or remove `tag` on the shown Resource.
    ChangeTag {
        tag: String,
        add: bool,
    },
    /// More actions → Turn off: no harness loads the Resource; it stays in the Library.
    TurnOff,
    /// More actions → Turn on, or the Off line's Turn on: harnesses load it again.
    TurnOn,
    /// A Run with line's Copy button, by the line's position: copy what it says to type.
    CopyRunWith(usize),
    /// More actions → Show in Finder: reveal the Resource's file or bundle directory in Finder.
    ShowInFinder,
    /// More actions → Open in Editor: open the Resource's file in the default macOS editor.
    OpenInEditor,
}

/// The open inline tag picker: which Resource it opened on, and its New tag field.
struct DetailTagPopover {
    resource_id: domain::identifiers::ResourceId,
    input: Entity<InputState>,
    _subscription: Subscription,
}

pub(crate) struct ResourceDetailView {
    inspector: Entity<ResourceInspectorView>,
    /// Shown in place of the header facts and body while it is open.
    version_history: Entity<VersionHistory>,
    /// The Library's sources, for the source line.
    sources: Entity<SourcesState>,
    /// What waits for the user's yes, for the request banner.
    requests: Entity<crate::routes::library::library_requests::LibraryRequests>,
    /// The shown Skill's publications, for its Marketplace rows.
    publications: Entity<crate::routes::resources::publish::publications::Publications>,
    /// The Library route, for pending mutations and the Library's tag list.
    library_route: Entity<LibraryRoute>,
    /// The route that owns this pane; held weakly so the pane does not keep its owner alive.
    route: WeakEntity<super::ResourceRoute>,
    /// The header meets the window's top edge, so its background drags the window.
    window_drag: WindowDrag,
    /// The name heading, where focus goes once a banner whose button acted goes away.
    heading_focus: gpui::FocusHandle,
    /// More actions, where a sheet opened from its menu returns focus.
    more_actions_focus: gpui::FocusHandle,
    /// A banner's button acted on this Resource; once that banner goes, focus moves to the
    /// heading instead of being lost with the button.
    focus_heading_after: Option<(domain::identifiers::ResourceId, Banner)>,
    /// The inline tag picker state while open.
    tag_popover: Option<DetailTagPopover>,
    /// The Resource whose long description is shown in full (Show more).
    expanded_description: Option<domain::identifiers::ResourceId>,
    /// What the shown detail alone determines, derived once per detail instead of every render.
    derivations: DetailDerivations,
    /// Whether the shown Resource had a change in progress when last rendered; the Library
    /// route is observed for this and for Library tags while the tag popover is open.
    mutation_pending: bool,
    _subscriptions: Vec<Subscription>,
}

/// What the pane derives from the detail alone, keyed by the detail it came from. The detail is
/// shared and immutable while shared: holding it here makes an in-place update
/// (`Arc::make_mut`) copy it, so a changed detail is always a different `Arc` and all of this is
/// derived again. Lines that also read the sources, publications, or the clock are made per
/// render.
#[derive(Clone)]
struct Derived {
    harnesses: Arc<[domain::harness::HarnessId]>,
    run_with: Option<Arc<RunWith>>,
    facts: Arc<[InstallationFact]>,
    excluded_targets: Arc<[facts::ExcludedTarget]>,
    taken_files: Arc<[SharedString]>,
    taken_copies: facts::TakenCopies,
    delivery_notes: Arc<[SharedString]>,
}

#[derive(Default)]
struct DetailDerivations(Option<(Arc<ResourceDetail>, Derived)>);

impl DetailDerivations {
    fn derived(&mut self, detail: &Arc<ResourceDetail>, home: Option<&str>) -> Derived {
        if let Some((cached, derived)) = &self.0
            && Arc::ptr_eq(cached, detail)
        {
            return derived.clone();
        }
        let shared = |lines: Vec<String>| lines.into_iter().map(SharedString::from).collect();
        let derived = Derived {
            harnesses: available_harnesses(detail).into(),
            run_with: run_with(detail).map(Arc::new),
            facts: installation_facts(detail, home).into(),
            excluded_targets: excluded_target_lines(detail).into(),
            taken_files: shared(taken_file_lines(detail)),
            taken_copies: facts::TakenCopies {
                lines: taken_copy_lines(detail)
                    .into_iter()
                    .zip(taken_copy_reasons(detail))
                    .zip(taken_copy_kinds(detail))
                    .map(|((text, reason), kind)| facts::TakenCopyLine {
                        text: text.into(),
                        reason: reason.map(SharedString::from),
                        kind,
                    })
                    .collect(),
                targets: taken_copy_targets(detail).into(),
            },
            delivery_notes: shared(
                override_file_lines(detail)
                    .into_iter()
                    .chain(also_loaded_lines(detail))
                    .collect::<Vec<_>>(),
            ),
        };
        self.0 = Some((Arc::clone(detail), derived.clone()));
        derived
    }
}

/// Which of the details' banners a button acted from.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Banner {
    /// "Files in your Library were changed or removed".
    Damaged,
    /// "Updates paused" or "Update available".
    Follow,
    /// "Claude wants … to run tools without asking".
    Request,
}

impl EventEmitter<ResourceDetailEvent> for ResourceDetailView {}

impl ResourceDetailView {
    /// Show more / Show less on the shown Resource's description.
    pub(super) fn toggle_description(&mut self, cx: &mut Context<Self>) {
        let shown = self
            .route
            .upgrade()
            .and_then(|route| route.read(cx).selected_id_cloned(cx));
        self.expanded_description = if self.expanded_description == shown {
            None
        } else {
            shown
        };
        cx.notify();
    }

    pub(crate) fn new(
        inspector: Entity<ResourceInspectorView>,
        route: &Entity<super::ResourceRoute>,
        selection: &Entity<Selection>,
        library_route: &Entity<LibraryRoute>,
        version_history: Entity<VersionHistory>,
        library: &Entity<
            crate::routes::library::library_session_controller::LibrarySessionController,
        >,
        cx: &mut Context<Self>,
    ) -> Self {
        let sources = library.read(cx).sources().clone();
        let requests = library.read(cx).requests().clone();
        let publications = library.read(cx).publish().read(cx).publications().clone();
        let content_text = inspector.read(cx).content_text().clone();
        let mut subscriptions = vec![
            cx.observe(&sources, |_, _, cx| cx.notify()),
            cx.observe(&requests, |_, _, cx| cx.notify()),
            cx.observe(&publications, |_, _, cx| cx.notify()),
            cx.observe(&version_history, |_, _, cx| cx.notify()),
            cx.observe(&inspector, |_, _, cx| cx.notify()),
            cx.observe(&content_text, |_, _, cx| cx.notify()),
            cx.observe(route, |_, _, cx| cx.notify()),
            cx.observe(selection, |_, _, cx| cx.notify()),
            // Re-render when the shown Resource's pending mutation flips, or when the Library's
            // tag list changes while the inline tag popover is open.
            cx.observe(library_route, |this, _, cx| {
                if this.tag_popover.is_some()
                    || this.shown_mutation_pending(cx) != this.mutation_pending
                {
                    cx.notify();
                }
            }),
        ];
        // Whether any harness gets the Library decides who says a Resource is installed nowhere.
        if let Some(supervisor) = cx.try_global::<desktop_app::supervisor::ApplicationSupervisor>()
        {
            let availability = supervisor.harness_availability().clone();
            subscriptions.push(cx.observe(&availability, |_, _, cx| cx.notify()));
            // The Harnesses row's action follows where Setup is.
            let stage = desktop_app::setup_stage::SetupStageModel::get(cx);
            subscriptions.push(cx.observe(&stage, |_, _, cx| cx.notify()));
        }
        Self {
            inspector,
            version_history,
            sources,
            requests,
            publications,
            library_route: library_route.clone(),
            route: route.downgrade(),
            window_drag: WindowDrag::default(),
            heading_focus: cx.focus_handle(),
            more_actions_focus: cx.focus_handle(),
            focus_heading_after: None,
            tag_popover: None,
            expanded_description: None,
            derivations: DetailDerivations::default(),
            mutation_pending: false,
            _subscriptions: subscriptions,
        }
    }

    pub(super) fn open_tag_popover(
        &mut self,
        resource_id: domain::identifiers::ResourceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (input, subscription) =
            crate::routes::library::library_collection_view::tag_popover::new_tag_input(
                window,
                cx,
                Self::add_typed_tag,
            );
        self.tag_popover = Some(DetailTagPopover {
            resource_id,
            input,
            _subscription: subscription,
        });
        cx.notify();
    }

    pub(super) fn close_tag_popover(&mut self, cx: &mut Context<Self>) {
        if self.tag_popover.take().is_some() {
            cx.notify();
        }
    }

    pub(super) fn add_typed_tag(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(popover) = &self.tag_popover else {
            return;
        };
        let Some(tag) = domain::identifiers::tag_name(&popover.input.read(cx).value()) else {
            return;
        };
        popover
            .input
            .update(cx, |input, cx| input.set_value("", window, cx));
        cx.emit(ResourceDetailEvent::ChangeTag { tag, add: true });
    }
}

/// A click handler for a banner's button: reports `event` and remembers that focus moves to
/// the heading once `banner` goes.
fn banner_action(
    view: WeakEntity<ResourceDetailView>,
    banner: Banner,
    event: ResourceDetailEvent,
) -> impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static {
    move |_, _, cx| {
        let _ = view.update(cx, |view, cx| {
            view.focus_heading_after = view
                .route
                .upgrade()
                .and_then(|route| {
                    route
                        .read(cx)
                        .shown_detail()
                        .map(|detail| detail.resource.id.clone())
                })
                .map(|resource_id| (resource_id, banner));
            cx.emit(event.clone());
        });
    }
}

/// A click handler that reports `event` from the detail pane.
fn emit_on_click(
    view: WeakEntity<ResourceDetailView>,
    event: ResourceDetailEvent,
) -> impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static {
    move |_, _, cx| {
        let _ = view.update(cx, |_, cx| cx.emit(event.clone()));
    }
}

impl ResourceDetailView {
    fn detail_header(
        &self,
        route: &super::ResourceRoute,
        resource: &Resource,
        compact: bool,
        refresh_failed: bool,
        mutation_pending: bool,
        cx: &Context<Self>,
    ) -> DetailHeader {
        let edit_session = route.edit_session();
        let model_invocation = edit_session.map_or(
            resource.invocation_policy.allow_model_invocation,
            |session| {
                session
                    .current_snapshot()
                    .invocation_policy()
                    .allow_model_invocation
            },
        );
        let inspector = self.inspector.read(cx);
        DetailHeader {
            view: cx.weak_entity(),
            heading_focus: self.heading_focus.clone(),
            more_actions_focus: self.more_actions_focus.clone(),
            window_drag: self.window_drag.clone(),
            compact,
            kind: resource.kind,
            name: inspector.name().clone(),
            refreshing: route.inspector().refreshing(),
            refresh_failed,
            // The unsaved row says when an edit is unsaved, so the header does not repeat it.
            edit_status: render_resource_edit_status(
                edit_session
                    .map(ResourceEditSession::status)
                    .filter(|status| *status != ResourceEditStatus::Dirty),
                route.workflow.edit.drafts.persistence(),
                route.resource_edit_draft_status().1.as_ref(),
                inspector.saved_feedback(),
                cx,
            ),
            edit: if inspector.editing() {
                EditState::Editing {
                    save: edit_session.map_or(SaveState::Unavailable, SaveState::of),
                }
            } else {
                EditState::Reading
            },
            actions: DetailActions {
                kind: resource.kind,
                model_invocation: (resource.kind != ResourceKind::Instruction)
                    .then_some(model_invocation),
                mutation_pending,
                local_path: None,
                shareable: resource.kind == ResourceKind::Skill,
                // The Evals page lists a skill whose files hold `evals/` as having an eval.
                eval: (resource.kind == ResourceKind::Skill).then(|| {
                    resource
                        .files
                        .iter()
                        .any(|file| file.relative_path.starts_with("evals/"))
                }),
                turn_off: false,
                source: None,
            },
        }
    }

    /// The followed source's part of More actions: `None` when it follows no source.
    fn source_actions(
        &self,
        resource: &Resource,
        cx: &Context<Self>,
    ) -> Option<header::SourceActions> {
        let status = self.sources.read(cx).for_resource(&resource.id)?;
        let followed = match status.source.kind {
            domain::upstream::UpstreamSourceKind::Git { .. } => FollowedSource::Git,
            _ => FollowedSource::Pick,
        };
        // Settings › Sources lists every source but Kitling picks; Show all from names it there.
        let listed_source = (!matches!(
            status.source.kind,
            domain::upstream::UpstreamSourceKind::KitlingCatalog { .. }
        ))
        .then(|| {
            crate::routes::discover::sources::source_presenters::list_name(&status.source.kind)
        });
        Some(header::SourceActions {
            followed,
            listed_source,
        })
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one flat list of the pane's parts; its derivations live in helpers"
    )]
    fn render_detail(&mut self, compact: bool, cx: &Context<Self>) -> AnyElement {
        let Some(route) = self.route.upgrade() else {
            return div().into_any_element();
        };
        let route = route.read(cx);
        let session = route.inspector();
        let detail_error = session.error().is_some();
        // While the next detail is read, the one being left stands in for it (see
        // `render_stand_in`); it is never the selected detail.
        let (detail, stand_in) = match (route.shown_detail(), session.outgoing()) {
            // A Turn off or Turn on in flight shows from the click: the Off line and its action.
            (Some(detail), _) => (
                crate::routes::library::pending_projection::project_detail(
                    detail,
                    route.library_route.read(cx).pending_changes(),
                ),
                false,
            ),
            (None, Some(outgoing)) => (Arc::clone(outgoing), true),
            (None, None) => {
                return render_detail_placeholder(session, compact, &self.window_drag, cx);
            }
        };

        let resource = &detail.resource;
        if stand_in
            || self
                .tag_popover
                .as_ref()
                .is_some_and(|popover| popover.resource_id != resource.id)
        {
            self.tag_popover = None;
        }
        if !stand_in && self.version_history.read(cx).is_open() {
            return self.render_version_history(&resource.name, resource.kind, compact, cx);
        }
        let mutation_pending = route.detail_mutation_pending(&detail, cx);
        self.mutation_pending = mutation_pending;
        let editing = self.inspector.read(cx).editing();
        let home = display_home(cx);
        let derived = self.derivations.derived(&detail, home.as_deref());
        let mut header =
            self.detail_header(route, resource, compact, detail_error, mutation_pending, cx);
        // Show in Finder and Open in appear whenever the Resource has a local file/folder.
        let data_root = route.library.read(cx).data_root();
        header.actions.local_path = resource_local_path(&detail, data_root);
        // An Instruction is never off, so it has no switch; an Off Resource's Off line offers
        // Turn on.
        header.actions.turn_off = resource.kind != ResourceKind::Instruction && !detail.off;
        header.actions.source = self.source_actions(resource, cx);
        let now_ms = crate::features::relative_time::now_ms(cx);
        let head_origin = route.head_origin(now_ms);
        let source_line = self.source_line(resource, head_origin.as_ref(), cx);
        let lines = plugin_lines(
            &detail,
            route.plugin_copy_removal(),
            route.plugin_uninstall(),
        );
        let (follow_banner, check_banner) = {
            let sources = self.sources.read(cx);
            let mut check_stopped = false;
            let check_banner = sources.eval_runs().and_then(|runs| {
                let runs = runs.read(cx);
                let waiting = runs.waiting_update(&resource.id)?;
                let run = runs.run_of(&resource.id);
                check_stopped = waiting.check_stopped && run.is_none();
                crate::routes::evals::waiting_update::library_banner(
                    waiting,
                    run,
                    now_ms,
                    crate::features::relative_time::zone(cx),
                )
            });
            let follow_banner = sources.for_resource(&resource.id).and_then(|status| {
                let source = crate::routes::discover::sources::source_presenters::list_name(
                    &status.source.kind,
                );
                let mut banner = follow_banner(status.updates_of(&resource.id)?, &source)?;
                // Nothing tests the update while its check is stopped: say so, not that it is
                // being tested.
                if check_stopped {
                    banner.body =
                        crate::routes::resources::resource_presenters::check_stopped_follow(
                            &source,
                        );
                }
                Some(banner)
            });
            (follow_banner, check_banner)
        };
        let library_tags: Arc<[String]> = if self.tag_popover.is_some() {
            let mut tags = BTreeSet::new();
            if let Some(status) = self
                .library_route
                .read(cx)
                .model()
                .library_status_read_model
                .as_deref()
            {
                for tag in &status.tags {
                    tags.insert(tag.name.clone());
                }
            }
            for tag in &resource.tags {
                tags.insert(tag.clone());
            }
            tags.into_iter().collect::<Vec<_>>().into()
        } else {
            Arc::from([])
        };
        let tag_picker = facts::DetailTagPicker {
            resource_id: resource.id.clone(),
            library_tags,
            open: self.tag_popover.is_some(),
            input: self
                .tag_popover
                .as_ref()
                .map(|popover| popover.input.clone()),
        };
        // A kind's own page names the kind; only a mixed list (a Project's All tab) needs Type.
        let show_type = self.library_route.read(cx).model().kind_filter
            == crate::routes::library::library_projection::KindFilter::All;
        let facts = facts::FactsStrip {
            kind: resource.kind,
            show_type,
            harnesses: derived.harnesses,
            run_with: derived.run_with,
            versions: route.versions_fact(cx),
            version_picker: route.version_picker_fact(cx),
            tags: resource.tags.clone().into(),
            tag_picker,
            publications: self.publication_rows(&resource.id, cx),
            facts: derived.facts,
            source_line,
            permissions: crate::routes::resources::resource_presenters::permissions_fact(&detail),
            permissions_unreadable: detail.permissions_unreadable,
            off_line: off_fact(&detail).map(|reason| facts::OffLine {
                reason: reason.into(),
                busy: mutation_pending,
            }),
            excluded_targets: derived.excluded_targets,
            exception: delivery_exception(&detail, head_origin),
            plugin_lines: lines,
            taken_files: derived.taken_files,
            taken_copies: derived.taken_copies,
            delivery_notes: derived.delivery_notes,
            view: cx.weak_entity(),
            // Beside the list, the sidebar's footer says no harness gets anything; alone in a
            // compact window, the details still say it.
            library_says_no_harness: !compact
                && cx
                    .try_global::<desktop_app::supervisor::ApplicationSupervisor>()
                    .is_some_and(|supervisor| {
                        supervisor.harness_availability().read(cx).none_active()
                    }),
            inspector: self.inspector.clone(),
        };
        let summary = DetailSummary {
            files_damaged: detail.shown_files == ShownFiles::SavedCopy,
            request_banner: crate::routes::library::request_presenters::request_banner(
                self.requests.read(cx),
                &resource.id,
                &resource.name,
            ),
            follow_banner,
            check_banner,
            facts,
            description: ResourceDescriptionSnapshot::capture(
                &self.inspector,
                resource.kind,
                self.expanded_description.as_ref() == Some(&resource.id),
                cx.weak_entity(),
                cx,
            ),
        };
        let resource_name: SharedString = resource.name.clone().into();
        let body = if editing {
            SourceBody {
                resource_id: resource.id.clone(),
                resource_name,
                summary,
                compact,
                inspector: self.inspector.clone(),
            }
            .into_any_element()
        } else {
            // Only a clean edit session can take Remove one; a draft or a save in flight waits.
            let duplicate_title = !stand_in
                && route.inline_edit_status() == Some(super::InlineEditStatus::Clean)
                && route.edit_session().is_some_and(|session| {
                    has_duplicate_leading_title(session.current_snapshot().content())
                });
            PreviewBody {
                resource_id: resource.id.clone(),
                resource_name,
                summary,
                compact,
                duplicate_title,
                inspector: self.inspector.clone(),
            }
            .into_any_element()
        };
        let panel = div()
            .id("resource-inspector")
            .role(Role::Complementary)
            .aria_label(format!("Details for {}", resource.name))
            // Escape while editing cancels the edit, rather than closing the details.
            .when(editing, |this| {
                this.key_context(RESOURCE_EDITING_CONTEXT)
                    .on_action(cx.listener(|this, _: &CancelEditor, window, cx| {
                        if let Some(route) = this.route.upgrade() {
                            route.update(cx, |route, cx| {
                                route.cancel_resource_editing(window, cx);
                            });
                        }
                    }))
            })
            .flex()
            .flex_col()
            .w_full()
            .min_w(px(320.))
            .h_full()
            .overflow_hidden()
            // The open document canvas; the header and the frontmatter band are tinted above it.
            .bg(cx.theme().colors.list)
            .child(header)
            .children(
                route
                    .edit_session()
                    .filter(|session| shows_unsaved_row(session.status()))
                    .map(|_| render_unsaved_row(compact, cx)),
            )
            .children(
                // An Off Resource is in no harness on purpose; its Off line says so.
                (!detail.off && resource_detail_not_installed_anywhere(&detail))
                    .then(|| render_installed_nowhere(compact, mutation_pending, cx)),
            )
            .child(body);
        if stand_in {
            render_stand_in(panel)
        } else {
            panel.into_any_element()
        }
    }

    /// The source line of `resource`: its source's, or "Updates stopped" for one still as a
    /// source last delivered it but following none.
    fn source_line(
        &self,
        resource: &Resource,
        head_origin: Option<&(&domain::revision::RevisionOrigin, bool, Option<String>)>,
        cx: &App,
    ) -> Option<SourceLine> {
        let sources = self.sources.read(cx);
        if let Some(status) = sources.for_resource(&resource.id) {
            let now_ms = crate::features::relative_time::now_ms(cx);
            return Some(detail_source_line(status, sources, resource, now_ms));
        }
        match head_origin {
            Some((domain::revision::RevisionOrigin::ReceivedFromUpstream { source, .. }, ..))
                if sources.load() != SourcesLoad::NotLoaded =>
            {
                Some(stopped_line(source))
            }
            _ => None,
        }
    }

    /// The shown Skill's Marketplace rows.
    fn publication_rows(
        &self,
        resource_id: &domain::identifiers::ResourceId,
        cx: &App,
    ) -> Vec<facts::PublicationRow> {
        let publications = self.publications.read(cx);
        publications
            .of(resource_id)
            .iter()
            .map(|status| facts::PublicationRow {
                line: crate::routes::resources::publish::publications::publication_line(
                    status.state,
                    &status.publication.marketplace_name(),
                ),
                busy: publications.busy() == Some(status.publication.clone_path.as_path()),
                failure: publications
                    .failure_for(&status.publication.clone_path)
                    .map(ToOwned::to_owned),
            })
            .collect()
    }

    /// Whether the Resource the pane shows (or the one standing in) has a change in progress.
    fn shown_mutation_pending(&self, cx: &App) -> bool {
        let Some(route) = self.route.upgrade() else {
            return false;
        };
        let route = route.read(cx);
        route
            .shown_detail()
            .or_else(|| route.inspector().outgoing())
            .is_some_and(|detail| route.detail_mutation_pending(detail, cx))
    }
}

/// The outgoing detail, standing in while the next one is read, under a cover that takes every
/// click and scroll, so nothing on it can be used. The selection has already moved on, so an
/// Edit, Delete, or any other action here would act on the wrong Resource. It is not dimmed:
/// most reads answer within a frame or two, and a dim would itself flash on every switch.
fn render_stand_in(panel: impl IntoElement) -> AnyElement {
    div()
        .id("resource-inspector-outgoing")
        .relative()
        .size_full()
        .child(panel)
        .child(
            div()
                .id("resource-inspector-outgoing-cover")
                .absolute()
                .inset_0()
                .occlude(),
        )
        .into_any_element()
}

impl ResourceDetailView {
    /// Version history in place of the details. It keeps the details' header (wide: back where
    /// the kind tile sits, the title, close; narrow: back on its own line above the kind tile
    /// and the title), so moving between them does not shift the panel. "Version history" is the
    /// title; the Resource's name follows it, muted, and is cut short first. Escape anywhere in
    /// it returns to the details.
    fn render_version_history(
        &self,
        name: &str,
        kind: ResourceKind,
        compact: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let view = cx.weak_entity();
        let name = SharedString::from(name.to_owned());
        let back = icon_button(
            "version-history-back",
            format!("Back to {name}"),
            IconName::ArrowLeft,
            cx,
        )
        .on_click(emit_on_click(
            view.clone(),
            ResourceDetailEvent::LeaveVersionHistory,
        ))
        .into_any_element();
        let title = h_flex()
            .flex_1()
            .min_w_0()
            .items_end()
            .gap_2()
            .child(
                header::panel_title("version-history-title", VERSION_HISTORY_LABEL.into())
                    .flex_none()
                    .w_auto(),
            )
            .child(
                div()
                    .id("version-history-name")
                    .test_support()
                    .role(Role::Label)
                    .aria_label(name.clone())
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    // Bottom to bottom, this height puts it on the larger title's baseline.
                    .line_height(gpui::rems(1.625))
                    .text_color(cx.theme().muted_foreground)
                    .child(name.clone()),
            )
            .into_any_element();
        let header = if compact {
            header::compact_panel_header("version-history", back, None, kind, title, cx)
        } else {
            header::panel_header("version-history-header", back, title, cx)
                .child(header::close_button(&view, cx))
        };
        let header = self
            .window_drag
            .apply(div().id("version-history-titlebar").child(header));
        div()
            .id("resource-inspector")
            .role(Role::Complementary)
            .aria_label(format!("{VERSION_HISTORY_LABEL} for {name}"))
            .key_context(VERSION_HISTORY_CONTEXT)
            .on_action(cx.listener(|_, _: &LeaveVersionHistory, _, cx| {
                cx.emit(ResourceDetailEvent::LeaveVersionHistory);
            }))
            .flex()
            .flex_col()
            .w_full()
            .min_w(px(320.))
            .h_full()
            .overflow_hidden()
            .bg(cx.theme().colors.list)
            .child(header)
            .child(self.version_history.clone())
            .into_any_element()
    }
}

/// The title of the version history, and what the ways into it are called.
pub(super) const VERSION_HISTORY_LABEL: &str = "Version history";

/// The key context of the details while Edit is on, where Escape cancels the edit.
pub(crate) const RESOURCE_EDITING_CONTEXT: &str = "ResourceEditing";

/// The key context of the version history, where Escape returns to the details.
pub(crate) const VERSION_HISTORY_CONTEXT: &str = "VersionHistory";

/// A placeholder's one muted line.
fn placeholder_message(message: &'static str, cx: &Context<ResourceDetailView>) -> AnyElement {
    div()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(message)
        .into_any_element()
}

/// The pane before a detail is shown: loading, the load error, or a prompt to select an item.
/// A read says it is loading only once it has run past the loading delay, so a fast one never
/// flashes the message; until then the pane is empty under its close button. The pane fills the
/// details' width and its header matches theirs, so the close button sits where theirs does.
fn render_detail_placeholder(
    session: &ResourceInspectorSession,
    compact: bool,
    window_drag: &WindowDrag,
    cx: &Context<ResourceDetailView>,
) -> AnyElement {
    let view = cx.weak_entity();
    let content = if session.loading() {
        session.loading_slow().then(|| {
            div()
                .id("resource-detail-loading")
                .test_support()
                .role(Role::Status)
                .aria_label(LOADING_DETAILS)
                .child(placeholder_message(LOADING_DETAILS, cx))
                .into_any_element()
        })
    } else if session.error().is_some() {
        // The read's own error is logged where it arrives; the pane says what failed.
        Some(
            load_failed(
                "resource-detail-load-error",
                DETAIL_LOAD_FAILED,
                "resource-detail-retry",
                emit_on_click(view.clone(), ResourceDetailEvent::RetryDetail),
            )
            .into_any_element(),
        )
    } else {
        Some(placeholder_message("Select an item to view it.", cx))
    };
    div()
        .id("resource-inspector-empty")
        .role(Role::Complementary)
        .aria_label("Item details")
        .flex()
        .flex_col()
        .w_full()
        .when(!compact, |this| this.min_w(px(320.)))
        .h_full()
        .child(
            window_drag.apply(
                div()
                    .id("resource-detail-placeholder-titlebar")
                    .flex()
                    .items_center()
                    .when(compact, |this| {
                        this.px(px(PAGE_GUTTER)).justify_start().pt_4().child(
                            icon_button(
                                "back-to-library-loading",
                                "Back to Library",
                                IconName::ArrowLeft,
                                cx,
                            )
                            .on_click(emit_on_click(view.clone(), ResourceDetailEvent::Close)),
                        )
                    })
                    .when(!compact, |this| {
                        // The details' header, so its close button stays put when they load.
                        this.px(px(PAGE_GUTTER))
                            .h(px(RESOURCE_PANEL_HEADER_HEIGHT))
                            .flex_none()
                            .justify_end()
                            .bg(cx.theme().sidebar)
                            .border_b_1()
                            .border_color(cx.theme().border)
                            .child(
                                icon_button(
                                    "close-resource-details-loading",
                                    "Close details",
                                    IconName::Close,
                                    cx,
                                )
                                .mr(px(-header::CONTROL_GLYPH_INSET))
                                .on_click(emit_on_click(view.clone(), ResourceDetailEvent::Close)),
                            )
                    }),
            ),
        )
        .child(
            div()
                .flex()
                .flex_1()
                .items_center()
                .justify_center()
                .children(content),
        )
        .into_any_element()
}

/// What the pane says while a slow read runs.
const LOADING_DETAILS: &str = "Loading item details";

/// An edit is unsaved: typed, but not yet a version, so no AI harness has it.
const fn shows_unsaved_row(status: ResourceEditStatus) -> bool {
    matches!(
        status,
        ResourceEditStatus::Dirty | ResourceEditStatus::Invalid | ResourceEditStatus::Error
    )
}

/// One row under the header while an edit is unsaved, saying so; the header's Cancel and Save
/// act on it.
fn render_unsaved_row(compact: bool, cx: &Context<ResourceDetailView>) -> impl IntoElement {
    body::reader_column(compact).flex_none().pb_2().child(
        h_flex()
            .id("resource-unsaved-row")
            .test_support()
            .role(Role::Status)
            .aria_label("Unsaved edits, not in your harnesses yet")
            .items_center()
            .gap_2()
            .w_full()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(div().size_2().rounded_full().bg(cx.theme().warning))
            .child("Unsaved edits, not in your harnesses yet"),
    )
}

/// Every copy was removed outside Kitling. Reinstalling needs an install flow the desktop does
/// not have yet, so only the existing delete is offered.
fn render_installed_nowhere(
    compact: bool,
    mutation_pending: bool,
    cx: &Context<ResourceDetailView>,
) -> impl IntoElement {
    body::reader_column(compact).flex_none().pb_2().child(
        h_flex()
            .id("resource-installed-nowhere")
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_2()
            .w_full()
            .child(status_badge(
                "resource-installed-nowhere-badge",
                NOT_INSTALLED_ANYWHERE_LABEL,
                StatusTone::Neutral,
            ))
            .child(
                app_button("delete-installed-nowhere-resource", ButtonRole::Destructive)
                    .label("Delete from Library")
                    .disabled(mutation_pending)
                    .on_click(emit_on_click(cx.weak_entity(), ResourceDetailEvent::Delete)),
            ),
    )
}

impl ResourceDetailView {
    /// Once the banner whose button acted is gone (the Library took the answer), focus moves to
    /// the details heading: the button it was on no longer exists. Showing another Resource
    /// forgets it.
    fn settle_banner_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((resource_id, banner)) = self.focus_heading_after.clone() else {
            return;
        };
        let shown = self.route.upgrade().is_some_and(|route| {
            route
                .read(cx)
                .shown_detail()
                .is_some_and(|detail| detail.resource.id == resource_id)
        });
        if !shown {
            self.focus_heading_after = None;
            return;
        }
        let still_shown = match banner {
            Banner::Damaged => self.route.upgrade().is_some_and(|route| {
                route
                    .read(cx)
                    .shown_detail()
                    .is_some_and(|detail| detail.shown_files == ShownFiles::SavedCopy)
            }),
            Banner::Follow => self
                .sources
                .read(cx)
                .for_resource(&resource_id)
                .and_then(|status| status.updates_of(&resource_id))
                .is_some_and(|state| state != engine::upstream::FollowState::Following),
            Banner::Request => self.requests.read(cx).wants_more_tools(&resource_id),
        };
        if !still_shown {
            self.focus_heading_after = None;
            self.heading_focus.focus(window, cx);
        }
    }
}

impl Render for ResourceDetailView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let compact = window.viewport_size().width < px(LIBRARY_COMPACT_WIDTH);
        self.settle_banner_focus(window, cx);
        self.render_detail(compact, cx)
    }
}

impl super::ResourceRoute {
    /// The loaded detail of the selection, shared with the inspector.
    const fn shown_detail(&self) -> Option<&Arc<ResourceDetail>> {
        self.workflow.inspector.shared_detail()
    }

    fn detail_mutation_pending(&self, detail: &ResourceDetail, cx: &App) -> bool {
        self.library_route
            .read(cx)
            .resource_mutation_pending(&detail.resource.id)
    }

    fn followed_source(&self, cx: &App) -> Option<SourceTarget> {
        let detail = self.selected_detail()?;
        let sources = self.library.read(cx).sources().read(cx);
        let status = sources.for_resource(&detail.resource.id)?;
        Some(SourceTarget {
            resource_id: detail.resource.id.clone(),
            source_id: status.source.id.clone(),
            folder: None,
            name: detail.resource.name.clone(),
        })
    }

    /// Stop updates from More actions: after the same confirmation Settings asks, stops the
    /// source the Resource follows (its skills stay).
    fn stop_source_updates(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(SourceTarget {
            resource_id,
            source_id,
            ..
        }) = self.followed_source(cx)
        {
            let discover = self.library.read(cx).services().discover;
            discover.update(cx, |flow, cx| {
                flow.confirm_stop_updates(&source_id, resource_id, window, cx);
            });
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "One arm per event, read top to bottom"
    )]
    pub(crate) fn handle_detail_event(
        &mut self,
        event: ResourceDetailEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The outgoing stand-in is covered, but nothing it could still report acts on the
        // selection that has moved on; only closing the details does.
        if self.workflow.inspector.outgoing().is_some() && event != ResourceDetailEvent::Close {
            return;
        }
        match event {
            ResourceDetailEvent::Close => cx.emit(super::ResourceRouteEvent::CloseDetails),
            ResourceDetailEvent::RetryDetail => self.request_detail(window, cx),
            ResourceDetailEvent::SetModelInvocation(enabled) => {
                self.set_resource_model_invocation(enabled, cx);
            }
            ResourceDetailEvent::Delete => self.request_resource_deletion(window, cx),
            ResourceDetailEvent::SaveEdit => self.save_and_finish_editing(cx),
            ResourceDetailEvent::CancelEdit => self.discard_and_finish_editing(window, cx),
            ResourceDetailEvent::SetUpHarnesses => {
                cx.emit(super::ResourceRouteEvent::ManageHarnesses);
            }
            ResourceDetailEvent::FinishSetup => {
                crate::shell::editor_lifecycle::dispatch_to_shell(&crate::actions::ShowSetup, cx);
            }
            ResourceDetailEvent::ShowVersionHistory => {
                cx.emit(super::ResourceRouteEvent::ShowVersionHistory { select: None });
            }
            ResourceDetailEvent::OpenVersionMenu => self.load_version_menu(cx),
            ResourceDetailEvent::ChooseVersion(revision_id) => {
                self.choose_version(&revision_id, window, cx);
            }
            // View change opens on the current version: what it changed from the version before.
            ResourceDetailEvent::ViewChange => {
                let select = self
                    .selected_detail()
                    .map(|detail| detail.head_revision_id.clone());
                cx.emit(super::ResourceRouteEvent::ShowVersionHistory { select });
            }
            ResourceDetailEvent::SeeWaitingUpdate => {
                cx.emit(super::ResourceRouteEvent::ShowWaitingUpdate);
            }
            ResourceDetailEvent::RestoreFiles => {
                if let Some(detail) = self.selected_detail() {
                    let resource_id = detail.resource.id.clone();
                    let head = detail.head_revision_id.clone();
                    self.restore_files(resource_id, head, window, cx);
                }
            }
            ResourceDetailEvent::ResumeUpdates => {
                if let Some(detail) = self.selected_detail() {
                    let resource_id = detail.resource.id.clone();
                    self.resume_updates(resource_id, window, cx);
                }
            }
            ResourceDetailEvent::UseSourceUpdate => {
                if let Some(detail) = self.selected_detail() {
                    let resource_id = detail.resource.id.clone();
                    self.use_source_update(resource_id, window, cx);
                }
            }
            ResourceDetailEvent::RunEvalCheckAgain => {
                if let Some(detail) = self.selected_detail() {
                    let resource_id = detail.resource.id.clone();
                    self.run_eval_check_again(resource_id, window, cx);
                }
            }
            ResourceDetailEvent::SeeEvalCases => {
                if let Some(detail) = self.selected_detail() {
                    cx.emit(super::ResourceRouteEvent::SeeEvalCases(
                        detail.resource.id.clone(),
                    ));
                }
            }
            ResourceDetailEvent::LeaveVersionHistory => {
                cx.emit(super::ResourceRouteEvent::LeaveVersionHistory);
            }
            ResourceDetailEvent::StopUpdates => self.stop_source_updates(window, cx),
            ResourceDetailEvent::UpdateSource => {
                if let Some(SourceTarget { source_id, .. }) = self.followed_source(cx) {
                    let discover = self.library.read(cx).services().discover;
                    discover.update(cx, |flow, cx| flow.update_source(&source_id, cx));
                }
            }
            ResourceDetailEvent::AddNewMembers | ResourceDetailEvent::SkipNewMembers => {
                if let Some(SourceTarget { source_id, .. }) = self.followed_source(cx) {
                    let discover = self.library.read(cx).services().discover;
                    discover.update(cx, |flow, cx| {
                        if event == ResourceDetailEvent::AddNewMembers {
                            flow.add_new_members(&source_id, cx);
                        } else {
                            flow.skip_new_members(&source_id, cx);
                        }
                    });
                }
            }
            ResourceDetailEvent::CheckForUpdates => {
                if let Some(SourceTarget { source_id, .. }) = self.followed_source(cx) {
                    let discover = self.library.read(cx).services().discover;
                    discover.update(cx, |flow, cx| flow.check_sources(Some(source_id), cx));
                }
            }
            ResourceDetailEvent::Share => {
                if let Some(skill) = self.selected_detail().map(shared_skill) {
                    // After the menu closes, so the sheet returns focus to More actions.
                    let publish = self.library.read(cx).services().publish;
                    window.defer(cx, move |window, cx| {
                        publish.update(cx, |publish, cx| publish.open_share(skill, window, cx));
                    });
                }
            }
            ResourceDetailEvent::Publication(index, action) => {
                let Some(detail) = self.selected_detail() else {
                    return;
                };
                let skill = shared_skill(detail);
                let Some(clone) = self
                    .library
                    .read(cx)
                    .publish()
                    .read(cx)
                    .publications()
                    .read(cx)
                    .of(&skill.resource_id)
                    .get(index)
                    .map(|status| status.publication.clone_path.clone())
                else {
                    return;
                };
                let publish = self.library.read(cx).services().publish;
                publish.update(cx, |publish, cx| {
                    publish.publication_action(skill, clone, action, window, cx);
                });
            }
            ResourceDetailEvent::RemoveDuplicateTitle => self.remove_duplicate_title(window, cx),
            ResourceDetailEvent::OpenEvalSheet => {
                if let Some(detail) = self.selected_detail() {
                    cx.emit(super::ResourceRouteEvent::OpenEvalSheet(
                        detail.resource.id.clone(),
                    ));
                }
            }
            ResourceDetailEvent::ShowSource => {
                if let Some(SourceTarget { source_id, .. }) = self.followed_source(cx) {
                    let discover = self.library.read(cx).services().discover;
                    discover.update(cx, |flow, cx| flow.show_source(&source_id, cx));
                }
            }
            ResourceDetailEvent::ShowSourceMembers => {
                if let Some(SourceTarget { source_id, .. }) = self.followed_source(cx) {
                    let name = self
                        .library
                        .read(cx)
                        .sources()
                        .read(cx)
                        .status(&source_id)
                        .map_or_else(String::new, |status| {
                            crate::routes::discover::sources::source_presenters::list_name(
                                &status.source.kind,
                            )
                        });
                    self.set_source_filter(
                        Some(crate::routes::library::library_route::SourceFilter {
                            source_id,
                            name,
                        }),
                        cx,
                    );
                    self.focus_collection(window, cx);
                }
            }
            ResourceDetailEvent::OpenMarketplace => {
                if let Some(SourceTarget { source_id, .. }) = self.followed_source(cx) {
                    self.library.update(cx, |library, cx| {
                        library.discover().clone().update(cx, |flow, cx| {
                            flow.open_source_marketplace(&source_id, window, cx);
                        });
                    });
                }
            }
            ResourceDetailEvent::ChangeSourceFolder => {
                if let Some(target) = self.followed_source(cx) {
                    self.library.update(cx, |library, cx| {
                        library.discover().clone().update(cx, |flow, cx| {
                            flow.open_change_source_folder(target, window, cx);
                        });
                    });
                }
            }
            ResourceDetailEvent::AllowRequest | ResourceDetailEvent::DontAllowRequest => {
                if let Some(resource_id) = self
                    .selected_detail()
                    .map(|detail| detail.resource.id.clone())
                {
                    let answer = if event == ResourceDetailEvent::AllowRequest {
                        crate::routes::library::library_session_controller::requests::Answer::Allow
                    } else {
                        crate::routes::library::library_session_controller::requests::Answer::DontAllow
                    };
                    self.library.update(cx, |library, cx| {
                        library.answer_resource_request(&resource_id, answer, cx);
                    });
                }
            }
            ResourceDetailEvent::AllowPermissions => self.allow_declined_permissions(window, cx),
            ResourceDetailEvent::RemovePluginCopy(index) => {
                self.request_plugin_copy_removal(index, window, cx);
            }
            ResourceDetailEvent::UninstallPlugin(index) => {
                self.request_plugin_uninstall(index, window, cx);
            }
            ResourceDetailEvent::IncludeTarget(index) => self.include_target(index, window, cx),
            ResourceDetailEvent::TakenFile(index, choice) => {
                self.choose_for_taken_file(index, choice, window, cx);
            }
            ResourceDetailEvent::KeepTakenCopy(index) => {
                self.keep_taken_copy(index, window, cx);
            }
            ResourceDetailEvent::TrashTakenCopy(index) => {
                self.request_edited_copy_trash(index, window, cx);
            }
            ResourceDetailEvent::RemoveTakenCopyLink(index) => {
                if let Some(mutation) = self.selected_detail().and_then(|detail| {
                    crate::routes::resources::resource_presenters::taken_copy_remove_link_mutation(
                        detail, index,
                    )
                }) {
                    let install = self.library.read(cx).services().install;
                    install.update(cx, |flow, cx| {
                        flow.submit_target_choice(mutation, window, cx);
                    });
                }
            }
            ResourceDetailEvent::ReviewTakenCopy(index) => {
                self.review_taken_copy(index, window, cx);
            }
            ResourceDetailEvent::ShowTakenCopy(index) => {
                if let Some(copy) = self
                    .selected_detail()
                    .and_then(|detail| detail.taken_copies.get(index))
                {
                    cx.reveal_path(std::path::Path::new(&copy.path));
                }
            }
            ResourceDetailEvent::ReviewTakenCopyProject(index) => {
                if let Some(project_id) = self
                    .selected_detail()
                    .and_then(|detail| taken_copy_project(detail, index))
                {
                    cx.emit(super::ResourceRouteEvent::ShowProject(project_id));
                }
            }
            ResourceDetailEvent::OpenTakenCopyHolder(index) => {
                if let Some(holder) = self
                    .selected_detail()
                    .and_then(|detail| taken_copy_holders(detail).into_iter().nth(index))
                    .flatten()
                {
                    cx.emit(super::ResourceRouteEvent::OpenResource(holder));
                }
            }
            ResourceDetailEvent::ShowTag(index) => {
                if let Some(tag) = self
                    .selected_detail()
                    .and_then(|detail| detail.resource.tags.get(index).cloned())
                {
                    cx.emit(super::ResourceRouteEvent::ShowTag(tag));
                }
            }
            ResourceDetailEvent::ChangeTag { tag, add } => {
                if let Some(resource_id) = self
                    .selected_detail()
                    .map(|detail| detail.resource.id.clone())
                {
                    self.tag_resource(resource_id, &tag, add, window, cx);
                }
            }
            ResourceDetailEvent::TurnOff | ResourceDetailEvent::TurnOn => {
                if let Some(detail) = self.selected_detail() {
                    let target = super::turn_off::TurnOffTarget {
                        resource_id: detail.resource.id.clone(),
                        name: detail.resource.name.clone(),
                        kind: detail.resource.kind,
                    };
                    // The details show what changed: their Off line comes or goes.
                    let switch = match event {
                        ResourceDetailEvent::TurnOn => super::turn_off::Switch::On,
                        _ => super::turn_off::Switch::Off,
                    };
                    self.turn_off_resources(
                        vec![target],
                        switch,
                        super::turn_off::Announce::Refusals,
                        window,
                        cx,
                    );
                }
            }
            ResourceDetailEvent::CopyRunWith(index) => {
                let text = self
                    .selected_detail()
                    .and_then(|detail| run_with(detail)?.lines.into_iter().nth(index))
                    .map(|line| line.text);
                if let Some(text) = text {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.to_string()));
                    self.update_resource_inspector(cx, |inspector, cx| {
                        inspector.show_invocation_copied(index, cx);
                    });
                }
            }
            ResourceDetailEvent::ShowInFinder => {
                let path = self.selected_detail().and_then(|detail| {
                    resource_local_path(detail, self.library.read(cx).data_root())
                });
                if let Some(path) = path {
                    cx.reveal_path(&path);
                }
            }
            ResourceDetailEvent::OpenInEditor => {
                let path = self.selected_detail().and_then(|detail| {
                    resource_local_path(detail, self.library.read(cx).data_root())
                });
                if let Some(path) = path {
                    desktop_app::editors::open(&path, cx);
                }
            }
        }
    }
}

impl super::ResourceRoute {
    /// Allows exactly the permissions the selected Resource was installed without, as the app.
    /// The line goes once the Library's next detail lists none.
    fn allow_declined_permissions(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mutation) = self.selected_detail().and_then(allow_declined_mutation) else {
            return;
        };
        let install = self.library.read(cx).services().install;
        install.update(cx, |flow, cx| {
            flow.submit_target_choice(mutation, window, cx);
        });
    }

    /// A deselected Target's Send, by its position in the detail's excluded Targets.
    fn include_target(&self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some((resource_id, target_id)) = self.selected_detail().and_then(|detail| {
            detail
                .excluded_target_ids
                .get(index)
                .map(|target| (detail.resource.id.clone(), target.clone()))
        }) else {
            return;
        };
        let install = self.library.read(cx).services().install;
        install.update(cx, |flow, cx| {
            flow.include_target(resource_id, target_id, window, cx);
        });
    }

    /// Submits Replace or Keep for the `index`th taken instruction file. The line goes once the
    /// Library's next detail no longer names the file as taken.
    fn choose_for_taken_file(
        &self,
        index: usize,
        choice: TakenFileChoice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mutation) = self
            .selected_detail()
            .and_then(|detail| taken_file_mutation(detail, index, choice))
        else {
            return;
        };
        let install = self.library.read(cx).services().install;
        install.update(cx, |flow, cx| {
            flow.submit_target_choice(mutation, window, cx);
        });
    }

    /// Submits Keep theirs (`ExcludeTarget`) for the `index`th residual `NameInUse` taken copy.
    fn keep_taken_copy(&self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let mutations = self
            .selected_detail()
            .map_or_default(|detail| taken_copy_keep_mutations(detail, index));
        self.submit_target_choices(mutations, window, cx);
    }

    pub(crate) fn review_taken_copy(&self, index: usize, window: &Window, cx: &mut Context<Self>) {
        if let Some(detail) = self.selected_detail() {
            crate::routes::resources::taken_copy_review::open_taken_copy_review(
                detail,
                index,
                &self.library,
                window,
                cx,
            );
        }
    }

    pub(crate) fn submit_target_choices(
        &self,
        mutations: Vec<engine::mutations::LibraryMutation>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let install = self.library.read(cx).services().install;
        for mutation in mutations {
            install.update(cx, |flow, cx| {
                flow.submit_target_choice(mutation, window, cx);
            });
        }
    }
}

/// Allow on the declined-permissions line: approves exactly the permissions `detail` lists as
/// declined at their current digests. `None` when it lists none.
pub(crate) fn allow_declined_mutation(
    detail: &engine::read_models::ResourceDetail,
) -> Option<engine::mutations::LibraryMutation> {
    (!detail.declined_permissions.is_empty()).then(|| {
        engine::mutations::LibraryMutation::ApproveFiles {
            resource_id: detail.resource.id.clone(),
            approvals: detail.declined_permissions.clone(),
            request_id: None,
        }
    })
}

/// The Skill `detail` shows, as the Share sheet and its Marketplace rows name it.
fn shared_skill(
    detail: &ResourceDetail,
) -> crate::routes::resources::publish::share_sheet::SharedSkill {
    crate::routes::resources::publish::share_sheet::SharedSkill {
        resource_id: detail.resource.id.clone(),
        name: detail.resource.name.clone(),
        slug: detail.resource.slug.as_str().to_owned(),
    }
}

/// What each Target deselected at install or by Keep both gets instead, in the detail's order.
fn excluded_target_lines(
    detail: &engine::read_models::ResourceDetail,
) -> Vec<facts::ExcludedTarget> {
    detail
        .excluded_target_ids
        .iter()
        .map(|id| {
            let target = detail
                .targets
                .iter()
                .find(|target| target.id.as_str() == id.as_str());
            let own_version = target.filter(|target| {
                target.scope == domain::resource::Scope::User
                    && (detail.own_copy_targets.contains(id)
                        || detail.resource.sources.iter().any(|source| {
                            source.harness == target.harness
                                && source.scope == domain::resource::Scope::User
                                && source.status != domain::resource::SourceStatus::Missing
                        }))
            });
            own_version.map_or_else(
                || {
                    let label = target.map_or(id.as_str(), |target| target.label.as_str());
                    facts::ExcludedTarget {
                        text: format!("Not sent to {}", domain::trust::visible_text(label)).into(),
                        include: "Send",
                    }
                },
                |target| facts::ExcludedTarget {
                    text: format!(
                        "{} uses its own version",
                        runtime::harness_catalog::display_name(target.harness)
                    )
                    .into(),
                    include: "Undo",
                },
            )
        })
        .collect()
}

#[path = "resource_detail_body.rs"]
pub(crate) mod body;
#[path = "resource_detail_description.rs"]
mod description;
#[path = "resource_detail_facts.rs"]
pub(crate) mod facts;
#[path = "resource_detail_header.rs"]
pub(crate) mod header;

#[cfg(test)]
mod detail_derivations_tests {
    use super::DetailDerivations;
    use std::sync::Arc;

    #[test]
    fn derivations_are_made_once_per_detail() {
        let detail = Arc::new(desktop_app::resource_test_support::test_resource_detail(
            "resource:one",
            "revision:one",
            "# Body",
        ));
        let mut cache = DetailDerivations::default();
        let first = cache.derived(&detail, None).facts;
        assert!(Arc::ptr_eq(&first, &cache.derived(&detail, None).facts));

        // The route updates its detail in place; only the cache still shares it.
        let shown = Arc::as_ptr(&detail);
        let mut updated = detail;
        Arc::make_mut(&mut updated);
        assert_ne!(
            Arc::as_ptr(&updated),
            shown,
            "the cache's reference forces a copy"
        );
        assert!(!Arc::ptr_eq(&first, &cache.derived(&updated, None).facts));
    }
}
