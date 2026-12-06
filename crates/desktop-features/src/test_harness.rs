//! Shared presentation test harness over the side-effect-free builders in
//! [`crate::verify::mount`]: mounted test windows, deterministic settling,
//! notification counters, a bare editor window, and temporary Libraries opened through the real
//! supervisor.

use crate::routes::resource_editor::state::ResourceEditorState;
use crate::shell::desktop_shell::KitlingDesktop;
use crate::verify::mount::{init, seed_resource_page, test_shell};
use desktop_app::navigation::Route;
use desktop_app::preferences::ThemePreference;
use gpui::{
    App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render,
    StyleRefinement, Styled as _, Subscription, TestAppContext, VisualTestContext, Window,
    WindowOptions, div,
};
use std::{
    cell::{Cell, RefCell},
    path::Path,
    rc::Rc,
};

/// [`test_shell`] without a Library, as a window-view builder.
pub(crate) fn desktop(window: &mut Window, cx: &mut Context<KitlingDesktop>) -> KitlingDesktop {
    test_shell(None, ThemePreference::System, false)(window, cx)
}

/// A window whose root view is a Library-less shell, as the app's window hosts it.
pub(crate) fn shell_window(
    cx: &mut TestAppContext,
) -> (Entity<KitlingDesktop>, &mut VisualTestContext) {
    cx.update(init);
    cx.add_window_view(desktop)
}

/// [`shell_window`] inside the app's frame under a `Root`, so dialogs and sheets open and draw.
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

/// The Resources route's collection pane.
pub(crate) fn collection_pane(
    view: &KitlingDesktop,
    cx: &App,
) -> Entity<crate::routes::library::library_collection_view::ResourceCollectionView> {
    view.resource_route.read(cx).collection_view().clone()
}

/// The Resources route's inspector, which a selection's loaded detail builds.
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

/// Selects `resource_id` on the Resources route and shows or hides the inspector.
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

/// Opens a window whose root `wrap` builds around a Library-less shell that shows `route` and
/// `seed` loaded Skills. Nothing is drawn yet.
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

/// Hosts the whole shell frame: the mutation progress bar above the shell's sidebar, titlebar,
/// and current route content.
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

    /// The shell as an uncached child, so every window draw renders the shell and only the
    /// shell's own cached views can skip work.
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

/// Mounts the cached shell frame on `route` with six loaded Skills and draws it.
pub(crate) fn frame_harness(
    route: Route,
    cx: &mut TestAppContext,
) -> (Entity<KitlingDesktop>, &mut VisualTestContext) {
    let (view, _, cx) = mount(cx, route, 6, ShellFrame::cached);
    settle(cx);
    (view, cx)
}

/// Runs every ready task, then draws the window.
pub(crate) fn settle(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

/// The ids of the `name` rows the last frame drew, top to bottom. Rows keyed by their data
/// ([`desktop_ui::keyed_id`]) are found by where they are drawn when a test means "the first".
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

/// The id of the `n`th `name` row the last frame drew, top to bottom ([`keyed_rows`]).
pub(crate) fn nth_keyed(name: &'static str, n: usize, window: &gpui::Window) -> gpui::ElementId {
    keyed_rows(name, window)
        .into_iter()
        .nth(n)
        .unwrap_or_else(|| panic!("no {name} row {n} drawn"))
}

/// Draws the window afresh, running nothing else, and returns the label of every option it drew
/// (the Library list's rows and cards), top to bottom.
pub(crate) fn drawn_option_labels(cx: &mut VisualTestContext) -> Vec<String> {
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
        let mut options = gpui_base::test_support::snapshots(window)
            .iter()
            .filter(|node| node.role() == Some(gpui::Role::ListBoxOption))
            .filter_map(|node| Some((node.bounds().origin.y, node.label()?.to_owned())))
            .collect::<Vec<_>>();
        options.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        options.into_iter().map(|(_, label)| label).collect()
    })
}

/// Counts notifications of `entity`, so a test can prove a change bypassed it. Keep the
/// subscription alive for as long as the count matters.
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

/// A window holding a bare Resource editor state bound to an unattached Library session.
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

/// How many tests an "at any step" test is split into, so its steps run in parallel. Shard `k`
/// interrupts the operation after steps `k`, `k + STEP_SHARDS`, … until it answers, so together
/// the shards cover every step the single loop covered.
pub(crate) const STEP_SHARDS: usize = 4;
// The shards are written out as `steps_<k>_mod_4` tests; a different count needs other shards.
const _: () = assert!(
    STEP_SHARDS == 4,
    "write out one `steps_<k>_mod_N` test per shard"
);

/// The steps shard `first` of an "at any step" test interrupts at, up to `limit` (exclusive).
pub(crate) fn shard_steps(first: usize, limit: usize) -> impl Iterator<Item = usize> {
    (first..limit).step_by(STEP_SHARDS)
}

/// A temporary current-schema Library on disk.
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

    /// Everything in this Library's folder, in another folder. It keeps the Library's identity, so
    /// it opens only once this one closed, and it holds the same Resources under the same ids: an
    /// answer of this Library that reached it would really apply.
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

    /// Creates a Skill through the authoring path the app's own writes use.
    pub(crate) fn create_skill(
        &self,
        name: &str,
        content: &str,
    ) -> Result<domain::identifiers::ResourceId, Box<dyn std::error::Error>> {
        self.create_described_skill(name, "", content)
    }

    /// [`Self::create_skill`] with `description`, which may be empty: the Skill is invoked only
    /// by hand, so none is required and none is made up.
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

    /// Creates a Resource of `kind` carrying `tags`, through the authoring path the app's own
    /// writes use.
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

    /// Creates `harness`'s user-wide instructions, as Settings' Add instructions does.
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

    /// Creates a Prompt through the storage backend the app's own writes use.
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

    /// Applies `save` as the app does and returns the saved Context.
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

    /// Commits `content` over `expected_head` as another writer would.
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

    /// The Resource's committed head revision.
    pub(crate) fn head(
        &self,
        resource_id: &domain::identifiers::ResourceId,
    ) -> Result<domain::identifiers::RevisionId, Box<dyn std::error::Error>> {
        Ok(storage::library_store::LibraryStore::open(self.path())?
            .resource_head(resource_id)?
            .ok_or("the Resource has no head")?
            .revision_id)
    }

    /// The bundle digest of each Revision, newest first.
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

    /// How many Revisions the Resource's history holds.
    pub(crate) fn revision_count(
        &self,
        resource_id: &domain::identifiers::ResourceId,
    ) -> Result<usize, Box<dyn std::error::Error>> {
        Ok(storage::library_store::LibraryStore::open(self.path())?
            .resource_revisions(resource_id.as_str(), 100)?
            .len())
    }
}

/// Opens a window composed as the app composes its main window (`Root`, the app frame with its
/// dialog, sheet, and notification layers, and the shell registered for quit handling) whose
/// shell binds `library` through the real supervisor, then settles until the first Resource
/// page is shown. Registrations on this test thread start no native watcher; deliver watcher
/// batches with [`desktop_app::supervisor::SupervisorHandle::deliver_watch_batch_for_test`].
pub(crate) fn open_library<'a>(
    cx: &'a mut TestAppContext,
    library: &TempLibrary,
) -> (Entity<KitlingDesktop>, &'a mut VisualTestContext) {
    open_library_with(cx, library, |_| {})
}

/// [`open_library`], with `prepare` run on the installed supervisor before the window registers.
pub(crate) fn open_library_with<'a>(
    cx: &'a mut TestAppContext,
    library: &TempLibrary,
    prepare: impl FnOnce(&desktop_app::supervisor::SupervisorHandle),
) -> (Entity<KitlingDesktop>, &'a mut VisualTestContext) {
    open_library_at(cx, library.path(), prepare)
}

/// [`open_library_with`] on the Library folder `data_root`, which need not hold a Library.
pub(crate) fn open_library_at<'a>(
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
    settle_library(cx);
    (view, cx)
}

/// Opens another window on `library`, beside the one [`open_library`] opened in `cx`.
///
/// It has its own shell and subscription on the same supervisor, as when a person opens a
/// second window on the Library. Settles until its first Resource page is shown.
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

/// The app's main window, as [`open_library`] composes it, whose shell binds `data_root`.
///
/// `slot` receives the shell.
fn library_window(
    data_root: std::path::PathBuf,
    slot: Rc<RefCell<Option<Entity<KitlingDesktop>>>>,
) -> impl FnOnce(&mut Window, &mut Context<gpui_component::Root>) -> gpui_component::Root {
    move |window, cx| {
        let view =
            cx.new(|cx| test_shell(Some(data_root), ThemePreference::System, false)(window, cx));
        crate::shell::editor_lifecycle::register_window(&view, window, cx);
        *slot.borrow_mut() = Some(view.clone());
        let frame = cx.new(|cx| crate::shell::app_window::AppFrame::new(view, cx));
        gpui_component::Root::new(frame, window, cx)
    }
}

/// How many dialogs the window drew at its last draw, counted up from the bottom.
pub(crate) fn dialog_layers(cx: &mut VisualTestContext) -> usize {
    ["dialog-0", "dialog-1", "dialog-2", "dialog-3"]
        .into_iter()
        .take_while(|layer| cx.debug_bounds(layer).is_some())
        .count()
}

/// Drives Library work (registration, lanes, deliveries) and the window until both executors
/// are idle. The supervisor's work runs on the deterministic test executors, so a few passes
/// settle every chained step without real time passing.
pub(crate) fn settle_library(cx: &mut VisualTestContext) {
    for _ in 0..8 {
        cx.run_until_parked();
        cx.executor().run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
    }
}
