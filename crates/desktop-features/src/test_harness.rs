//! Shared presentation test harness over the side-effect-free builders in [`crate::verify::mount`].

use crate::routes::resource_editor::state::ResourceEditorState;
use crate::shell::desktop_shell::KitlingDesktop;
use crate::verify::mount::{init, seed_resource_page, test_shell};
use desktop_app::agent_setup::{
    CliInstall, CliInstallError, McpClient, McpConnectError, McpConnection,
};
use desktop_app::navigation::Route;
use desktop_app::preferences::ThemePreference;
use desktop_app::verify_faults::{ReadFault, VerifyFaults};
use domain::identifiers::ResourceId;
use gpui::{
    App, AppContext as _, Context, ElementId, Entity, IntoElement, ParentElement as _, Render,
    StyleRefinement, Styled as _, Subscription, TestAppContext, VisualTestContext, Window,
    WindowOptions, div,
};
use std::{
    cell::{Cell, RefCell},
    path::{Path, PathBuf},
    rc::Rc,
};

/// Setup confirmed with `harnesses` turned on, so Kitling delivers to them: what Usage and Evals
/// need before they show their pages.
pub(crate) fn deliver_to(harnesses: &[domain::harness::HarnessId], cx: &mut App) {
    drop(desktop_app::preference_writer::change_setup(
        desktop_app::preference_writer::SetupPreferenceChange::Harnesses {
            confirmed: true,
            enabled_mask: engine::harness_catalog::harnesses_to_mask(harnesses.iter().copied()),
            offered_mask: 0,
        },
        cx,
    ));
}

pub(crate) fn desktop(window: &mut Window, cx: &mut Context<KitlingDesktop>) -> KitlingDesktop {
    test_shell(
        None,
        ThemePreference::System,
        runtime::preferences::SetupLifecycle::Complete,
    )(window, cx)
}

pub(crate) fn shell_window(
    cx: &mut TestAppContext,
) -> (Entity<KitlingDesktop>, &mut VisualTestContext) {
    cx.update(init);
    cx.add_window_view(desktop)
}

pub(crate) fn root_shell_window(
    cx: &mut TestAppContext,
) -> (Entity<KitlingDesktop>, &mut VisualTestContext) {
    cx.update(init);
    let shell = Rc::new(RefCell::new(None));
    let slot = Rc::clone(&shell);
    let (_, cx) = cx.add_window_view(move |window, cx| {
        let view = cx.new(|cx| desktop(window, cx));
        *slot.borrow_mut() = Some(view.clone());
        let frame = cx.new(|cx| crate::shell::app_window::AppFrame::new(view, cx));
        gpui_component::Root::new(frame, window, cx)
    });
    let shell = shell
        .borrow_mut()
        .take()
        .unwrap_or_else(|| panic!("the window builds its shell"));
    (shell, cx)
}

pub(crate) fn collection_pane(
    view: &KitlingDesktop,
    cx: &App,
) -> Entity<crate::routes::library::library_collection_view::ResourceCollectionView> {
    view.resource_route.read(cx).collection_view().clone()
}

pub(crate) fn inspector(
    view: &KitlingDesktop,
    cx: &App,
) -> Entity<crate::routes::resources::resource_inspector::ResourceInspectorView> {
    view.resource_route
        .read(cx)
        .inspector_view()
        .cloned()
        .unwrap_or_else(|| panic!("the inspector is built once a selection opens it"))
}

pub(crate) fn select_resource(
    view: &KitlingDesktop,
    resource_id: &str,
    inspector_visible: Option<bool>,
    cx: &mut App,
) {
    view.resource_route.update(cx, |route, cx| {
        route.select(Some(desktop_app::test_id(resource_id)), cx);
        if let Some(visible) = inspector_visible {
            route.set_inspector_visible(visible, cx);
        }
    });
}

pub(crate) fn mount<H: Render>(
    cx: &mut TestAppContext,
    route: Route,
    seed: usize,
    wrap: impl FnOnce(Entity<KitlingDesktop>, &mut Context<H>) -> H + 'static,
) -> (Entity<KitlingDesktop>, Entity<H>, &mut VisualTestContext) {
    cx.update(init);
    let shell = Rc::new(RefCell::new(None));
    let slot = Rc::clone(&shell);
    let (harness, cx) = cx.add_window_view(move |window, cx| {
        let view = cx.new(|cx| desktop(window, cx));
        view.update(cx, |view, cx| {
            if seed > 0 {
                seed_resource_page(view, seed, cx)
                    .unwrap_or_else(|error| panic!("seeding failed: {error}"));
            }
            if view.route(cx) != route {
                view.set_route(route, window, cx);
            }
        });
        *slot.borrow_mut() = Some(view.clone());
        wrap(view, cx)
    });
    let shell = shell
        .borrow_mut()
        .take()
        .unwrap_or_else(|| panic!("the window builds its shell"));
    (shell, harness, cx)
}

pub(crate) struct ShellFrame {
    shell: Entity<KitlingDesktop>,
    mutation_progress: Entity<crate::shell::desktop_render::MutationProgressView>,
    cached: bool,
}

impl ShellFrame {
    /// The shell as the app's `AppFrame` hosts it, a cached view: a draw re-renders it only when
    /// it or a descendant notified.
    pub(crate) fn cached(shell: Entity<KitlingDesktop>, cx: &mut Context<Self>) -> Self {
        Self::new(shell, true, cx)
    }

    pub(crate) fn uncached(shell: Entity<KitlingDesktop>, cx: &mut Context<Self>) -> Self {
        Self::new(shell, false, cx)
    }

    fn new(shell: Entity<KitlingDesktop>, cached: bool, cx: &App) -> Self {
        let mutation_progress = shell.read(cx).mutation_progress().clone();
        Self {
            shell,
            mutation_progress,
            cached,
        }
    }
}

impl Render for ShellFrame {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let shell = if self.cached {
            self.shell
                .clone()
                .cached(StyleRefinement::default().size_full())
                .into_any_element()
        } else {
            div()
                .size_full()
                .child(self.shell.clone())
                .into_any_element()
        };
        div()
            .size_full()
            .relative()
            .child(shell)
            .child(self.mutation_progress.clone())
    }
}

pub(crate) fn frame_harness(
    route: Route,
    cx: &mut TestAppContext,
) -> (Entity<KitlingDesktop>, &mut VisualTestContext) {
    let (view, _, cx) = mount(cx, route, 6, ShellFrame::cached);
    settle(cx);
    (view, cx)
}

pub(crate) fn sheet_chain(cx: &VisualTestContext) -> Vec<gpui::AnyWindowHandle> {
    let root = gpui::VisualContext::window_handle(cx);
    cx.cx.update(|app| {
        std::iter::once(root)
            .chain(app.sheets_above(root))
            .collect()
    })
}

pub(crate) fn topmost_sheet(cx: &VisualTestContext) -> Option<gpui::AnyWindowHandle> {
    let root = gpui::VisualContext::window_handle(cx);
    cx.cx.update(|app| app.sheets_above(root).last())
}

pub(crate) fn settle(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    for handle in sheet_chain(cx) {
        let _ = cx.cx.update_window(handle, |_, window, cx| {
            window.draw(cx).clear(cx);
        });
    }
}

/// Re-renders every view and draws a fresh frame in the window and any attached sheets.
pub(crate) fn redraw(cx: &mut VisualTestContext) {
    for handle in sheet_chain(cx) {
        let _ = cx.cx.update_window(handle, |_, window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
    }
}

/// Whether the last drawn frame (of the topmost sheet or the main window) has an element with `id`.
pub(crate) fn rendered(id: impl Into<ElementId>, cx: &mut VisualTestContext) -> bool {
    let id = id.into();
    for handle in sheet_chain(cx).into_iter().rev() {
        let found = cx
            .cx
            .update_window(handle, |_, window, _| {
                gpui_base::test_support::find(window, &[], &id).is_some()
            })
            .unwrap_or(false);
        if found {
            return true;
        }
    }
    false
}

/// Whether a freshly drawn frame has an element with `id`.
pub(crate) fn drawn(id: impl Into<ElementId>, cx: &mut VisualTestContext) -> bool {
    redraw(cx);
    rendered(id, cx)
}

/// The accessible label of `id` on a freshly drawn frame; panics when `id` is not drawn.
pub(crate) fn label_of(id: impl Into<ElementId>, cx: &mut VisualTestContext) -> Option<String> {
    redraw(cx);
    let id = id.into();
    for handle in sheet_chain(cx).into_iter().rev() {
        if let Ok(Some(node)) = cx.cx.update_window(handle, |_, window, _| {
            gpui_base::test_support::find(window, &[], &id)
        }) {
            return node.label().map(str::to_owned);
        }
    }
    cx.update(|window, _| {
        desktop_ui::rendered_node(window, id)
            .label()
            .map(str::to_owned)
    })
}

/// Clicks the centre of `id` on a freshly drawn frame, without settling afterwards.
pub(crate) fn click(id: impl Into<ElementId>, cx: &mut VisualTestContext) {
    redraw(cx);
    let id = id.into();
    if let Some(sheet) = topmost_sheet(cx)
        && let Ok(Some(node)) = cx.cx.update_window(sheet, |_, window, _| {
            gpui_base::test_support::find(window, &[], &id)
        })
    {
        let center = node.bounds().center();
        let _ = cx.cx.update_window(sheet, |_, window, cx| {
            window.dispatch_event(
                gpui::PlatformInput::MouseDown(gpui::MouseDownEvent {
                    position: center,
                    button: gpui::MouseButton::Left,
                    click_count: 1,
                    ..Default::default()
                }),
                cx,
            );
            window.dispatch_event(
                gpui::PlatformInput::MouseUp(gpui::MouseUpEvent {
                    position: center,
                    button: gpui::MouseButton::Left,
                    click_count: 1,
                    ..Default::default()
                }),
                cx,
            );
        });
        return;
    }
    let center = cx.update(|window, _| desktop_ui::rendered_node(window, id).bounds().center());
    cx.simulate_click(center, gpui::Modifiers::default());
}
pub(crate) fn notice_count(cx: &mut VisualTestContext) -> usize {
    cx.update(|window, cx| gpui_component::WindowExt::notifications(window, cx).len())
}

pub(crate) type TestResult = Result<(), Box<dyn std::error::Error>>;

/// `#[gpui::test]` functions return `()`: each scenario returns a `Result` and fails here.
pub(crate) fn check(result: TestResult) {
    if let Err(error) = result {
        panic!("{error}");
    }
}

/// Selects `resource_id` as a click on its row in the collection would, then settles.
pub(crate) fn select(
    view: &Entity<KitlingDesktop>,
    resource_id: &ResourceId,
    cx: &mut VisualTestContext,
) {
    let collection = view.read_with(cx, collection_pane);
    collection.update(cx, |_, cx| {
        cx.emit(
            crate::routes::library::library_collection_view::ResourceCollectionEvent::Select {
                resource_id: resource_id.clone(),
            },
        );
    });
    settle_library(cx);
}

pub(crate) fn advance_past_every_retry(cx: &mut VisualTestContext) {
    for pause in crate::busy_backoff::BUSY_BACKOFF {
        cx.executor().advance_clock(pause);
        settle_library(cx);
    }
}

/// Advances the test clock `steps` times by 100 ms, asserting before each step that none of
/// `errors` is drawn.
pub(crate) fn advance_quietly(errors: &[&'static str], steps: usize, cx: &mut VisualTestContext) {
    for step in 0..steps {
        for &id in errors {
            assert!(!drawn(id, cx), "{id} drawn at step {step}");
        }
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(100));
        settle_library(cx);
    }
}

pub(crate) fn fault(faults: &[ReadFault], cx: &TestAppContext) {
    cx.update(|cx| VerifyFaults::install(cx, faults));
}

pub(crate) fn fault_in(faults: &[ReadFault], cx: &mut VisualTestContext) {
    cx.update(|_, cx| VerifyFaults::install(cx, faults));
}

pub(crate) fn any_keyed_row(name: &'static str, cx: &mut VisualTestContext) -> bool {
    redraw(cx);
    cx.update(|window, _| !keyed_rows(name, window).is_empty())
}

#[derive(Clone, Copy)]
pub(crate) enum HistoryStep {
    Back,
    Forward,
}

pub(crate) fn step_history(
    shell: &Entity<KitlingDesktop>,
    step: HistoryStep,
    cx: &mut VisualTestContext,
) {
    shell.update_in(cx, |shell, window, cx| match step {
        HistoryStep::Back => shell.navigate_back(&crate::actions::NavigateBack, window, cx),
        HistoryStep::Forward => {
            shell.navigate_forward(&crate::actions::NavigateForward, window, cx);
        }
    });
    cx.run_until_parked();
}

/// Opens the shell's Library again, as a re-open from the menu does.
pub(crate) fn reopen_shell(
    shell: &mut KitlingDesktop,
    window: &mut Window,
    cx: &mut Context<KitlingDesktop>,
) {
    shell
        .library
        .update(cx, |library, cx| library.open_library(window, cx));
}

pub(crate) fn keyed_rows(name: &'static str, window: &gpui::Window) -> Vec<gpui::ElementId> {
    let parent = gpui::ElementId::from(name);
    let mut rows = gpui_base::test_support::snapshots(window)
        .iter()
        .filter_map(|node| match node.path().last()? {
            id @ gpui::ElementId::NamedChild(named, _) if **named == parent => {
                Some((node.bounds().origin.y, id.clone()))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    rows.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut ids = rows.into_iter().map(|(_, id)| id).collect::<Vec<_>>();
    ids.dedup();
    ids
}

pub(crate) fn nth_keyed(name: &'static str, n: usize, window: &gpui::Window) -> gpui::ElementId {
    keyed_rows(name, window)
        .into_iter()
        .nth(n)
        .unwrap_or_else(|| panic!("no {name} row {n} drawn"))
}

pub(crate) fn drawn_option_labels(cx: &mut VisualTestContext) -> Vec<String> {
    redraw(cx);
    cx.update(|window, _| {
        let mut options = gpui_base::test_support::snapshots(window)
            .iter()
            .filter(|node| node.role() == Some(gpui::Role::ListBoxOption))
            .filter_map(|node| Some((node.bounds().origin.y, node.label()?.to_owned())))
            .collect::<Vec<_>>();
        options.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        options.into_iter().map(|(_, label)| label).collect()
    })
}

pub(crate) fn notification_counter<T: 'static>(
    entity: &Entity<T>,
    cx: &mut VisualTestContext,
) -> (Rc<Cell<usize>>, Subscription) {
    cx.update(|_, cx| {
        let count = Rc::new(Cell::new(0));
        let counter = Rc::clone(&count);
        let subscription = cx.observe(entity, move |_, _| counter.set(counter.get() + 1));
        (count, subscription)
    })
}

struct EditorHost;

impl Render for EditorHost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

pub(crate) fn editor_window(
    cx: &TestAppContext,
) -> (Entity<ResourceEditorState>, VisualTestContext) {
    cx.update(init);
    let editor = Rc::new(RefCell::new(None));
    let slot = Rc::clone(&editor);
    let window = cx.update(|cx| {
        cx.open_window(WindowOptions::default(), move |window, cx| {
            let library =
                crate::routes::library::library_session_controller::LibrarySessionController::unattached(window, cx);
            *slot.borrow_mut() =
                Some(cx.new(|cx| ResourceEditorState::for_window(library, window, cx)));
            cx.new(|_| EditorHost)
        })
        .unwrap_or_else(|error| panic!("test window should open: {error}"))
    });
    let editor = editor
        .borrow_mut()
        .take()
        .unwrap_or_else(|| panic!("the window builds its editor"));
    (editor, VisualTestContext::from_window(window.into(), cx))
}

pub(crate) const STEP_SHARDS: usize = 4;
const _: () = assert!(
    STEP_SHARDS == 4,
    "the shards are written out as `steps_<k>_mod_4` tests: write out one per shard"
);

pub(crate) fn shard_steps(first: usize, limit: usize) -> impl Iterator<Item = usize> {
    (first..limit).step_by(STEP_SHARDS)
}

pub(crate) struct TempLibrary {
    root: tempfile::TempDir,
}

impl TempLibrary {
    pub(crate) fn new() -> std::io::Result<Self> {
        let root = tempfile::tempdir()?;
        desktop_app::library_test_support::write_current_schema_library(root.path());
        Ok(Self { root })
    }

    pub(crate) fn path(&self) -> &Path {
        self.root.path()
    }

    pub(crate) fn twin(&self) -> std::io::Result<Self> {
        fn copy(from: &Path, to: &Path) -> std::io::Result<()> {
            for entry in std::fs::read_dir(from)? {
                let entry = entry?;
                let target = to.join(entry.file_name());
                if entry.file_type()?.is_dir() {
                    std::fs::create_dir_all(&target)?;
                    copy(&entry.path(), &target)?;
                } else if !entry.file_name().to_string_lossy().ends_with("-shm") {
                    std::fs::copy(entry.path(), &target)?;
                }
            }
            Ok(())
        }
        let root = tempfile::tempdir()?;
        copy(self.path(), root.path())?;
        Ok(Self { root })
    }

    pub(crate) fn create_skill(
        &self,
        name: &str,
        content: &str,
    ) -> Result<domain::identifiers::ResourceId, Box<dyn std::error::Error>> {
        self.create_described_skill(name, "", content)
    }

    pub(crate) fn create_described_skill(
        &self,
        name: &str,
        description: &str,
        content: &str,
    ) -> Result<domain::identifiers::ResourceId, Box<dyn std::error::Error>> {
        let resource = storage::authoring::ResourceAuthoring::default().create_resource(
            self.path(),
            domain::inputs::CreateResourceInput {
                name: name.into(),
                description: description.into(),
                kind: domain::resource::ResourceKind::Skill,
                content: content.into(),
                tags: Vec::new(),
                invocation_policy: domain::resource::InvocationPolicy::default(),
            },
        )?;
        Ok(resource.id.clone())
    }

    pub(crate) fn create_tagged(
        &self,
        name: &str,
        kind: domain::resource::ResourceKind,
        tags: &[&str],
    ) -> Result<domain::identifiers::ResourceId, Box<dyn std::error::Error>> {
        let resource = storage::authoring::ResourceAuthoring::default().create_resource(
            self.path(),
            domain::inputs::CreateResourceInput {
                name: name.into(),
                description: format!("{name}, tagged."),
                kind,
                content: format!("# {name}"),
                tags: tags.iter().map(|tag| (*tag).to_owned()).collect(),
                invocation_policy: domain::resource::InvocationPolicy::default(),
            },
        )?;
        Ok(resource.id.clone())
    }

    pub(crate) fn create_harness_instruction(
        &self,
        harness: domain::harness::HarnessId,
        content: &str,
    ) -> Result<domain::identifiers::ResourceId, Box<dyn std::error::Error>> {
        let resource = storage::authoring::ResourceAuthoring::default()
            .create_harness_instruction(
                &harnesses::file_approvals::NativeDeliveryRules,
                self.path(),
                harness,
                content.into(),
            )?;
        Ok(resource.id.clone())
    }

    pub(crate) fn create_prompt(
        &self,
        name: &str,
        content: &str,
    ) -> Result<domain::prompt_context::Prompt, Box<dyn std::error::Error>> {
        use engine::prompts::{PromptApplication as _, PromptMutation, PromptMutationOutcome};
        let mut backend = library_backend::SqliteLibraryBackend::new(
            self.path().to_path_buf(),
            harnesses::inventory::HarnessEnvironment::for_home(self.path().join("home")),
        );
        let outcome = backend.mutate_prompt(
            &PromptMutation::Create {
                input: domain::inputs::CreatePromptInput {
                    name: name.into(),
                    description: String::new(),
                    content: content.into(),
                    content_format: domain::prompt_context::ContentFormat::Markdown,
                },
            },
            &engine::operation::Actor::app(),
        )?;
        let PromptMutationOutcome::Prompt(prompt) = outcome else {
            return Err("creating the prompt returned no prompt".into());
        };
        Ok(*prompt)
    }

    pub(crate) fn save_context(
        &self,
        save: domain::content_proposal::ContextSave,
    ) -> Result<domain::prompt_context::ContextCollection, Box<dyn std::error::Error>> {
        let outcome = self.mutate_context(
            &engine::contexts::ContextMutation::Save {
                save,
                expected_updated_at: None,
            },
            &engine::operation::Actor::app(),
        )?;
        let engine::contexts::ContextMutationOutcome::Collection(collection) = outcome else {
            return Err("saving the Context returned no Context".into());
        };
        Ok(collection)
    }

    pub(crate) fn mutate_context(
        &self,
        mutation: &engine::contexts::ContextMutation,
        actor: &engine::operation::Actor,
    ) -> Result<engine::contexts::ContextMutationOutcome, Box<dyn std::error::Error>> {
        use engine::contexts::ContextApplication as _;
        let mut backend = library_backend::SqliteLibraryBackend::new(
            self.path().to_path_buf(),
            harnesses::inventory::HarnessEnvironment::for_home(self.path().join("home")),
        );
        Ok(backend.mutate_context(mutation, actor)?)
    }

    pub(crate) fn update_skill(
        &self,
        resource_id: &domain::identifiers::ResourceId,
        name: &str,
        content: &str,
        expected_head: &domain::identifiers::RevisionId,
    ) -> Result<(), Box<dyn std::error::Error>> {
        storage::authoring::ResourceAuthoring::default().update_resource(
            self.path(),
            domain::inputs::UpdateResourceInput {
                id: resource_id.clone(),
                name: name.into(),
                description: String::new(),
                content: content.into(),
                tags: Vec::new(),
                invocation_policy: domain::resource::InvocationPolicy::default(),
            },
            &domain::lineage::Precondition::Head(expected_head.clone()),
        )?;
        Ok(())
    }

    pub(crate) fn head(
        &self,
        resource_id: &domain::identifiers::ResourceId,
    ) -> Result<domain::identifiers::RevisionId, Box<dyn std::error::Error>> {
        Ok(storage::library_store::LibraryStore::open(self.path())?
            .resource_head(resource_id)?
            .ok_or("the Resource has no head")?
            .revision_id)
    }

    #[track_caller]
    pub(crate) fn assert_deleted(&self, resource_id: &domain::identifiers::ResourceId, why: &str) {
        let head = storage::library_store::LibraryStore::open(self.path())
            .and_then(|store| store.resource_head(resource_id));
        assert!(
            matches!(head, Ok(None)),
            "{why}: the Resource has a head or is unreadable: {head:?}"
        );
    }

    pub(crate) fn revision_digests(
        &self,
        resource_id: &domain::identifiers::ResourceId,
    ) -> Result<Vec<String>, Box<dyn std::error::Error>> {
        Ok(storage::library_store::LibraryStore::open(self.path())?
            .resource_revisions(resource_id.as_str(), 100)?
            .iter()
            .map(|revision| revision.content().bundle_digest.to_string())
            .collect())
    }

    pub(crate) fn revision_count(
        &self,
        resource_id: &domain::identifiers::ResourceId,
    ) -> Result<usize, Box<dyn std::error::Error>> {
        Ok(storage::library_store::LibraryStore::open(self.path())?
            .resource_revisions(resource_id.as_str(), 100)?
            .len())
    }
}

pub(crate) fn open_library<'a>(
    cx: &'a mut TestAppContext,
    library: &TempLibrary,
) -> (Entity<KitlingDesktop>, &'a mut VisualTestContext) {
    open_library_with(cx, library, |_| {})
}

pub(crate) fn open_library_with<'a>(
    cx: &'a mut TestAppContext,
    library: &TempLibrary,
    prepare: impl FnOnce(&desktop_app::supervisor::SupervisorHandle),
) -> (Entity<KitlingDesktop>, &'a mut VisualTestContext) {
    open_library_at(cx, library.path(), prepare)
}

pub(crate) fn open_library_at<'a>(
    cx: &'a mut TestAppContext,
    data_root: &Path,
    prepare: impl FnOnce(&desktop_app::supervisor::SupervisorHandle),
) -> (Entity<KitlingDesktop>, &'a mut VisualTestContext) {
    let (view, cx) = open_library_unsettled(cx, data_root, prepare);
    settle_library(cx);
    (view, cx)
}

/// [`open_library_at`] before anything settles: the Library is opening but not attached yet.
pub(crate) fn open_library_unsettled<'a>(
    cx: &'a mut TestAppContext,
    data_root: &Path,
    prepare: impl FnOnce(&desktop_app::supervisor::SupervisorHandle),
) -> (Entity<KitlingDesktop>, &'a mut VisualTestContext) {
    cx.update(|cx| {
        init(cx);
        desktop_app::supervisor::ApplicationSupervisor::install_for_test(cx);
        prepare(
            &cx.global::<desktop_app::supervisor::ApplicationSupervisor>()
                .handle(),
        );
    });
    let shell = Rc::new(RefCell::new(None));
    let (_, cx) = cx.add_window_view(library_window(data_root.to_path_buf(), Rc::clone(&shell)));
    let view = shell
        .borrow_mut()
        .take()
        .unwrap_or_else(|| panic!("the window builds its shell"));
    view.update_in(cx, |view, window, cx| {
        view.library
            .update(cx, |library, cx| library.start_library_watcher(window, cx));
    });
    (view, cx)
}

/// Installs a stub executable under `home/.local/bin` so strict install detection treats the
/// corresponding built-in harness as installed in hermetic tests.
pub(crate) fn install_harness_stub(home: &Path, command: &str) {
    let bin = home.join(".local/bin").join(command);
    if let Some(parent) = bin.parent() {
        std::fs::create_dir_all(parent).unwrap_or_else(|error| panic!("bin dir: {error}"));
    }
    std::fs::write(&bin, "#!/bin/sh\n").unwrap_or_else(|error| panic!("stub {command}: {error}"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755))
            .unwrap_or_else(|error| panic!("chmod {command}: {error}"));
    }
}
pub(crate) fn open_library_at_home<'a>(
    cx: &'a mut TestAppContext,
    library: &TempLibrary,
    home: &Path,
    enabled: impl IntoIterator<Item = domain::harness::HarnessId>,
) -> (Entity<KitlingDesktop>, &'a mut VisualTestContext) {
    let host = runtime::harness_host::HarnessHost::at_home(home, true, enabled);
    cx.update(|cx| {
        init(cx);
        desktop_app::supervisor::ApplicationSupervisor::install(cx, host, true);
    });
    let shell = Rc::new(RefCell::new(None));
    let (_, cx) = cx.add_window_view(library_window(
        library.path().to_path_buf(),
        Rc::clone(&shell),
    ));
    let view = shell
        .borrow_mut()
        .take()
        .unwrap_or_else(|| panic!("the window builds its shell"));
    view.update_in(cx, |view, window, cx| {
        view.library
            .update(cx, |library, cx| library.start_library_watcher(window, cx));
    });
    settle_library(cx);
    (view, cx)
}

pub(crate) fn open_another_window(
    cx: &mut VisualTestContext,
    library: &TempLibrary,
) -> (Entity<KitlingDesktop>, VisualTestContext) {
    let shell = Rc::new(RefCell::new(None));
    let window = cx.add_window(library_window(
        library.path().to_path_buf(),
        Rc::clone(&shell),
    ));
    let view = shell
        .borrow_mut()
        .take()
        .unwrap_or_else(|| panic!("the window builds its shell"));
    let mut other = VisualTestContext::from_window(window.into(), cx);
    view.update_in(&mut other, |view, window, cx| {
        view.library
            .update(cx, |library, cx| library.start_library_watcher(window, cx));
    });
    settle_library(&mut other);
    (view, other)
}

fn library_window(
    data_root: std::path::PathBuf,
    slot: Rc<RefCell<Option<Entity<KitlingDesktop>>>>,
) -> impl FnOnce(&mut Window, &mut Context<gpui_component::Root>) -> gpui_component::Root {
    move |window, cx| {
        let view = cx.new(|cx| {
            test_shell(
                Some(data_root),
                ThemePreference::System,
                runtime::preferences::SetupLifecycle::Complete,
            )(window, cx)
        });
        crate::shell::editor_lifecycle::register_window(&view, window, cx);
        *slot.borrow_mut() = Some(view.clone());
        let frame = cx.new(|cx| crate::shell::app_window::AppFrame::new(view, cx));
        gpui_component::Root::new(frame, window, cx)
    }
}

pub(crate) fn dialog_layers(cx: &mut VisualTestContext) -> usize {
    let overlay_dialogs = ["dialog-0", "dialog-1", "dialog-2", "dialog-3"]
        .into_iter()
        .take_while(|layer| cx.debug_bounds(layer).is_some())
        .count();
    let native_sheets = sheet_chain(cx).len().saturating_sub(1);
    overlay_dialogs + native_sheets
}

pub(crate) fn settle_library(cx: &mut VisualTestContext) {
    for _ in 0..8 {
        cx.run_until_parked();
        cx.executor().run_until_parked();
        for handle in sheet_chain(cx) {
            let _ = cx.cx.update_window(handle, |_, window, cx| {
                window.draw(cx).clear(cx);
            });
        }
    }
}

/// An editors port that finds `installed` (the first opens source files) and records what it is
/// asked to open.
pub(crate) struct RecordedEditors {
    installed: Vec<desktop_app::editors::Editor>,
    opened: std::sync::Mutex<Vec<(std::path::PathBuf, desktop_app::editors::OpenWith)>>,
}

impl RecordedEditors {
    pub(crate) fn install(
        installed: &[desktop_app::editors::Editor],
        cx: &mut gpui::App,
    ) -> std::sync::Arc<Self> {
        let editors = std::sync::Arc::new(Self {
            installed: installed.to_vec(),
            opened: std::sync::Mutex::default(),
        });
        desktop_app::host::Host {
            editors: editors.clone(),
            ..desktop_app::host::Host::inert()
        }
        .install(cx);
        editors
    }

    pub(crate) fn opened(&self) -> Vec<(std::path::PathBuf, desktop_app::editors::OpenWith)> {
        self.opened
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl desktop_app::editors::Editors for RecordedEditors {
    fn found(&self) -> desktop_app::editors::EditorsFound {
        desktop_app::editors::EditorsFound {
            installed: self.installed.clone(),
            source_default: self.installed.first().copied(),
        }
    }

    fn open(&self, path: &std::path::Path, with: desktop_app::editors::OpenWith) {
        self.opened
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((path.to_path_buf(), with));
    }
}

/// The command-line tool installed, with some harnesses connected; Connect registers Kitling in
/// the rest.
pub(crate) struct Connections(std::sync::Mutex<Vec<domain::harness::HarnessId>>);

impl Connections {
    pub(crate) fn with(
        connected: impl IntoIterator<Item = domain::harness::HarnessId>,
    ) -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self(std::sync::Mutex::new(connected.into_iter().collect())))
    }

    fn connected(&self) -> std::sync::MutexGuard<'_, Vec<domain::harness::HarnessId>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl desktop_app::agent_setup::AgentSetup for Connections {
    fn cli_install(&self) -> CliInstall {
        CliInstall::Installed("/usr/local/bin/kitling".into())
    }
    fn install_cli(&self) -> Result<PathBuf, CliInstallError> {
        Err(CliInstallError::Sandboxed)
    }
    fn settings_path(&self, _: McpClient) -> Option<PathBuf> {
        None
    }
    fn connection(&self, client: McpClient) -> McpConnection {
        if self.connected().contains(&client.harness()) {
            McpConnection::Connected
        } else {
            McpConnection::NotConnected
        }
    }
    fn settings_file_to_open(&self, _: McpClient) -> std::io::Result<Option<PathBuf>> {
        Ok(None)
    }
    fn connect(&self, client: McpClient) -> Result<(), McpConnectError> {
        self.connected().push(client.harness());
        Ok(())
    }
    fn install_command_line_tools(&self) {}
    fn uninstall_plugin(&self, _: domain::harness::HarnessId, _: &str) -> Result<(), String> {
        Ok(())
    }
    fn switch_plugin_skill(
        &self,
        _: domain::harness::HarnessId,
        _: &str,
        _: bool,
    ) -> Result<(), String> {
        Ok(())
    }
}
