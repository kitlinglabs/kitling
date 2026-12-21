use super::prepare_app;
use gpui::{IntoElement, PromptLevel, Render, TestAppContext, Window, div};

struct Blank;

impl Render for Blank {
    fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
        div()
    }
}

#[gpui::test]
fn a_sandboxed_prompt_renders_in_the_window_never_as_a_native_alert(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().unwrap_or_else(|error| panic!("temp home: {error}"));
    cx.update(|cx| {
        prepare_app(desktop_app::host::Host::inert(), home.path(), cx)
            .unwrap_or_else(|error| panic!("prepare_app: {error:#}"));
    });
    let (_, cx) = cx.add_window_view(|_, _| Blank);
    let answer = cx.update(|window, cx| {
        window.prompt(
            PromptLevel::Warning,
            "Delete?",
            None,
            &["Delete", "Cancel"],
            cx,
        )
    });
    cx.run_until_parked();
    let in_window = cx.update(|window, _| window.has_active_prompt());
    drop(answer);
    assert!(
        in_window,
        "the prompt went to the platform instead of the window"
    );
}

#[gpui::test]
fn a_sandboxed_prompt_can_be_read_and_answered(cx: &mut TestAppContext) {
    use gpui_verify::execute;
    use gpui_verify::query::{Query, RoleName};
    use gpui_verify::scenario::Act;

    let home = tempfile::tempdir().unwrap_or_else(|error| panic!("temp home: {error}"));
    cx.update(|cx| {
        prepare_app(desktop_app::host::Host::inert(), home.path(), cx)
            .unwrap_or_else(|error| panic!("prepare_app: {error:#}"));
    });
    let (_, cx) = cx.add_window_view(|_, _| Blank);
    let detail = "This permanently deletes this Resource from your Library and from every \
                  AI harness it is installed in. You can undo it right after.";
    let answer = cx.update(|window, cx| {
        window.prompt(
            PromptLevel::Critical,
            "Delete Code Review everywhere?",
            Some(detail),
            &[
                gpui::PromptButton::cancel("Cancel"),
                gpui::PromptButton::ok("Delete"),
            ],
            cx,
        )
    });
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let nodes = cx.update(|window, _| execute::frame_nodes(window));
    let named = |role: RoleName, name: &str| Query::role(role).named(name).find(&nodes).len();
    assert_eq!(named(RoleName::Button, "Cancel"), 1, "{nodes:#?}");
    assert_eq!(named(RoleName::Button, "Delete"), 1, "{nodes:#?}");
    let dialog = nodes
        .iter()
        .find(|node| node.label.as_deref() == Some("Delete Code Review everywhere?"))
        .unwrap_or_else(|| panic!("the dialog is not named by its message: {nodes:#?}"));
    let body = nodes
        .iter()
        .find(|node| node.label.as_deref() == Some(detail))
        .unwrap_or_else(|| panic!("the body is not a named node: {nodes:#?}"));
    assert!(
        body.bounds.right() <= dialog.bounds.right() && body.bounds.left() >= dialog.bounds.left(),
        "the body {:?} runs past the dialog {:?}",
        body.bounds,
        dialog.bounds
    );

    let clicked = execute::apply(
        &Act::Click(Query::role(RoleName::Button).named("Delete")),
        |input| {
            cx.update(|window, cx| input(window, cx))?;
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
            Ok(())
        },
    );
    assert_eq!(clicked, Ok(()));
    let answered = cx.update(|window, _| !window.has_active_prompt());
    assert!(answered, "the click did not answer the prompt");
    assert_eq!(
        futures::executor::block_on(answer).ok(),
        Some(1),
        "the click answered with Delete's index"
    );
}

/// List rows and Run with read the supervisor's prefix; Settings and Setup read the stored
/// one. A sandbox starts as a new Library does (prefix `kitling`), and a change in Settings
/// reaches both.
#[gpui::test]
fn a_sandboxed_window_names_one_prefix_in_the_list_and_in_settings(cx: &mut TestAppContext) {
    use crate::routes::resources::resource_presenters::current_plugin_name as list_prefix;
    use crate::routes::settings::prefix_settings::{current_prefix, save_prefix};

    let home = tempfile::tempdir().unwrap_or_else(|error| panic!("temp home: {error}"));
    cx.update(|cx| {
        prepare_app(desktop_app::host::Host::inert(), home.path(), cx)
            .unwrap_or_else(|error| panic!("prepare_app: {error:#}"));
    });
    let read = |cx: &mut TestAppContext| cx.update(|cx| (list_prefix(cx), current_prefix()));
    assert_eq!(read(cx), ("kitling".to_owned(), "kitling".to_owned()));

    cx.update(|cx| save_prefix("af", cx))
        .unwrap_or_else(|error| panic!("save_prefix: {error}"));
    assert_eq!(read(cx), ("af".to_owned(), "af".to_owned()));
}

#[gpui::test]
#[allow(clippy::needless_pass_by_ref_mut, reason = "`#[gpui::test]` context")]
fn the_setup_route_mounts_on_its_first_step(cx: &mut TestAppContext) {
    use super::{MountLibrary, MountPlan, app_root};
    use crate::routes::setup::setup_route::SetupStep;
    use desktop_app::navigation::Route;
    use desktop_app::preferences::ThemePreference;
    use gpui::WindowOptions;

    let home = tempfile::tempdir().unwrap_or_else(|error| panic!("temp home: {error}"));
    cx.update(|cx| {
        prepare_app(desktop_app::host::Host::inert(), home.path(), cx)
            .unwrap_or_else(|error| panic!("prepare_app: {error:#}"));
    });
    let plan = MountPlan {
        route: Route::Setup,
        library: MountLibrary::Unbacked { resources: 0 },
        theme: ThemePreference::Light,
        faults: Vec::new(),
        picks: false,
        project: None,
    };
    let shell = cx.update(|cx| {
        let mut mounted = None;
        cx.open_window(WindowOptions::default(), |window, cx| {
            let (root, shell, shown) = app_root(&plan, window, cx);
            shown.unwrap_or_else(|error| panic!("mount: {error}"));
            mounted = Some(shell);
            root
        })
        .unwrap_or_else(|error| panic!("open_window: {error:#}"));
        mounted.unwrap_or_else(|| panic!("the window was built without a shell"))
    });
    cx.run_until_parked();
    let (route, step, awaiting) = cx.read(|cx| {
        let shell = shell.read(cx);
        let setup = shell.setup_route.read(cx);
        (
            shell.route(cx),
            setup.step(),
            setup.session().awaiting_choices(),
        )
    });
    assert_eq!(route, Route::Setup);
    assert_eq!(step, SetupStep::Tools);
    assert!(awaiting, "a first run waits for the harness choices");
}
