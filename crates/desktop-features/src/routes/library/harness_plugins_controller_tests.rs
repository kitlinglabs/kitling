use super::{InstallEnd, PluginQueue};
use crate::routes::discover::discover_presenters::{PLUGIN_UNAVAILABLE, PluginOffer};
use crate::routes::library::install_questions_view::ReviewSheet;

use crate::test_harness::{TempLibrary, open_library, settle_library};
use domain::harness::HarnessId;

fn offer(plugin: &str) -> PluginOffer {
    PluginOffer {
        plugin: plugin.into(),
        repository: "kitling.invalid/acme/plugins".into(),
        missing: vec![HarnessId::Codex],
    }
}

fn installed(whole: bool) -> InstallEnd {
    InstallEnd::Installed {
        whole,
        items: 1,
        replaced: Vec::new(),
    }
}

#[test]
fn every_end_is_recorded_for_the_summary() {
    let mut queue = PluginQueue::new(
        vec![
            offer("whole"),
            offer("with-hooks"),
            offer("skipped"),
            offer("changed"),
            offer("unread"),
        ],
        Vec::new(),
    );
    let next = |queue: &mut PluginQueue| {
        let (_, read) = queue
            .begin_read()
            .unwrap_or_else(|| panic!("a plugin waits"));
        assert!(queue.is_turn(&read));
    };
    next(&mut queue);
    queue.ended(installed(true));
    next(&mut queue);
    queue.ended(installed(false));
    next(&mut queue);
    queue.ended(InstallEnd::Cancelled);
    next(&mut queue);
    let changed = "A copy of review in Claude Code changed while adding. Nothing installed.";
    queue.ended(InstallEnd::Failed(changed.to_owned()));
    next(&mut queue);
    queue.read_failed(super::COULDNT_READ_MARKETPLACE);
    assert!(queue.begin_read().is_none(), "every plugin was read");
    let summary = queue.summary();
    assert_eq!(
        summary.line(),
        "Added 2 of 5 (1 in part) · 2 couldn't be added"
    );
    assert_eq!(
        summary.failure_lines(),
        [
            format!("changed: {changed}"),
            format!("unread: {}", super::COULDNT_READ_MARKETPLACE),
        ]
    );
}

#[test]
fn a_retry_keeps_earlier_successes_in_its_summary() {
    let mut queue = PluginQueue::new(
        vec![offer("added"), offer("kept"), offer("failed")],
        Vec::new(),
    );
    for end in [
        installed(true),
        InstallEnd::KeptYours,
        InstallEnd::Failed("Couldn't find this plugin".to_owned()),
    ] {
        assert!(queue.begin_read().is_some());
        queue.ended(end);
    }
    let first = queue.summary();
    assert_eq!(
        first.line(),
        "Added 1 of 3 · 1 kept yours · 1 couldn't be added"
    );

    let mut retry = PluginQueue::retrying(&first, Vec::new());
    let (offer, _) = retry
        .begin_read()
        .unwrap_or_else(|| panic!("the failed plugin waits"));
    assert_eq!(offer.name(), "failed");
    retry.ended(installed(false));
    assert!(retry.begin_read().is_none(), "only the failed one is tried");
    let summary = retry.summary();
    assert_eq!(summary.line(), "Added 2 of 3 (1 in part) · 1 kept yours");
    assert_eq!(
        summary.added_lines(),
        ["added: Added", "failed: Added in part"]
    );
}

#[gpui::test]
fn a_marketplace_read_once_serves_each_of_its_plugins(cx: &mut gpui::TestAppContext) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (view, cx) = open_library(cx, &library);
    let acme = |plugin: &str| PluginOffer {
        repository: "github.com/acme/plugins".into(),
        ..offer(plugin)
    };
    view.update_in(cx, |view, window, cx| {
        view.library.update(cx, |library, cx| {
            let mut queue = PluginQueue::new(
                vec![
                    acme("tool-0"),
                    acme("tool-1"),
                    acme("gone"),
                    offer("elsewhere"),
                ],
                Vec::new(),
            );
            queue.marketplaces.insert(
                "github.com/acme/plugins".into(),
                Some(crate::routes::discover::discover_picks::tests::marketplace(
                    2,
                )),
            );
            library.begin_plugin_queue(queue, window, cx);
        });
    });
    settle_library(cx);
    // Nothing came over, so the one summary sheet names each and why.
    let failed = (0..4usize)
        .map(|index| label(cx, ("queue-summary-failure", index)))
        .collect::<Vec<_>>();
    let needs_git = crate::routes::library::install_sheet_presenters::NEEDS_GIT;
    assert_eq!(
        failed,
        [
            ("tool-0", needs_git),
            ("tool-1", needs_git),
            ("gone", super::NO_LONGER_LISTED),
            ("elsewhere", PLUGIN_UNAVAILABLE),
        ]
        .map(|(plugin, line)| Some(format!("{plugin}: {line}")))
    );
}

#[gpui::test]
fn cancel_while_reading_stops_the_queue(cx: &mut gpui::TestAppContext) {
    use crate::test_harness::dialog_layers;
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let cache = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
    let (view, cx) = open_library(cx, &library);
    cx.update(|_, cx| {
        desktop_app::supervisor::sources::GitService::install(Some(cache.path()), cx);
    });
    view.update_in(cx, |view, window, cx| {
        view.library.update(cx, |library, cx| {
            library.start_plugin_queue(vec![offer("one"), offer("two")], window, cx);
        });
    });
    // Before the read answers: the sheet is open, reading the first plugin.
    assert_eq!(dialog_layers(cx), 1, "the review sheet opened at once");
    assert_eq!(
        label(cx, "review-sheet-reading").as_deref(),
        Some("Reading 1 of 2 plugins…")
    );
    let sheet = view.read_with(cx, |view, cx| {
        view.library
            .read(cx)
            .plugin_queue
            .as_ref()
            .and_then(|queue| queue.sheet.clone())
            .unwrap_or_else(|| panic!("the queue holds its sheet"))
    });
    cx.update(|window, cx| ReviewSheet::cancel(&sheet, window, cx));
    settle_library(cx);
    assert_eq!(dialog_layers(cx), 0, "Cancel closed the sheet");
    assert_eq!(notices(cx), 0, "a cancelled queue says nothing");
    assert!(
        view.read_with(cx, |view, cx| view.library.read(cx).plugin_queue.is_none()),
        "the queue stopped"
    );
}

#[gpui::test]
fn the_reading_sheet_asks_in_place(cx: &mut gpui::TestAppContext) {
    use super::super::one_click::tests::{plugin_with, preview_of};
    use crate::test_harness::dialog_layers;
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    library
        .create_skill("review", "# Mine\n")
        .unwrap_or_else(|error| panic!("{error}"));
    let previews = vec![preview_of(
        &library,
        plugin_with("review-kit", &[("skills/review/SKILL.md", THEIRS, false)]),
    )];
    let (view, cx) = open_library(cx, &library);
    queue_from(&view, previews, vec![offer("review-kit")], true, cx);
    assert_eq!(dialog_layers(cx), 1, "one sheet, reading then asking");
    assert!(asking(&view, cx), "the questions ask");
    let reading = cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
        gpui_base::test_support::find(window, &[], &"review-sheet-reading".into()).is_some()
    });
    assert!(!reading, "no longer reading");
    assert!(
        label(cx, "install-questions-add").is_some(),
        "the questions' own Add shows"
    );
    cx.simulate_keystrokes("enter");
    settle_library(cx);
    assert_eq!(dialog_layers(cx), 0, "Return added and closed the sheet");
    assert!(
        view.read_with(cx, |view, cx| view.library.read(cx).plugin_queue.is_none()),
        "the queue ended"
    );
}

/// The queue chosen in the old Library is reading a plugin when the window switches
/// Library; the queue ends rather than installing the next plugin into the new Library.
#[gpui::test]
fn a_switch_ends_the_plugin_queue(cx: &mut gpui::TestAppContext) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let other = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let cache = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
    let (view, cx) = open_library(cx, &library);
    cx.update(|_, cx| {
        desktop_app::supervisor::sources::GitService::install(Some(cache.path()), cx);
    });
    view.update_in(cx, |view, window, cx| {
        view.library.update(cx, |library, cx| {
            library.start_plugin_queue(vec![offer("one"), offer("two")], window, cx);
            assert!(library.plugin_queue.is_some(), "the queue did not start");
        });
    });
    settle_library(cx);
    view.update_in(cx, |view, window, cx| {
        view.switch_to_library(other.path(), window, cx);
    });

    assert_eq!(
        view.read_with(cx, |view, cx| view
            .library
            .read(cx)
            .plugin_queue
            .as_ref()
            .map(|queue| (
                matches!(queue.step, super::QueueStep::Reading(_)),
                queue.waiting.len()
            ))),
        None,
        "the old Library's queue went on in the new one (reading, waiting)"
    );
    settle_library(cx);
}

/// The picker opened over the old Library's plugins ends at a switch, like the other Library
/// sheets: its Add cannot start bringing them into the new Library.
#[gpui::test]
fn a_switch_ends_the_plugin_picker(cx: &mut gpui::TestAppContext) {
    use crate::test_harness::dialog_layers;
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let other = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let cache = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
    let (view, cx) = open_library(cx, &library);
    cx.update(|_, cx| {
        desktop_app::supervisor::sources::GitService::install(Some(cache.path()), cx);
    });
    view.update_in(cx, |view, window, cx| {
        view.library.update(cx, |library, cx| {
            library.show_plugin_picker(vec![offer("one")], Vec::new(), window, cx);
        });
    });
    settle_library(cx);
    assert_eq!(dialog_layers(cx), 1, "the picker did not open");
    view.update_in(cx, |view, window, cx| {
        view.switch_to_library(other.path(), window, cx);
    });
    settle_library(cx);
    assert_eq!(
        dialog_layers(cx),
        0,
        "the picker stayed open across the switch"
    );
    cx.update(|window, cx| {
        window.dispatch_action(
            Box::new(gpui_component::dialog::Confirm { secondary: false }),
            cx,
        );
    });
    assert!(
        view.read_with(cx, |view, cx| view.library.read(cx).plugin_queue.is_none()),
        "the old Library's picker started bringing its plugins into the new Library"
    );
    settle_library(cx);
}

fn queue_with_release_tools(
    view: &gpui::Entity<crate::shell::desktop_shell::KitlingDesktop>,
    library: &TempLibrary,
    offers: Vec<PluginOffer>,
    cx: &mut gpui::VisualTestContext,
) {
    let preview = super::super::one_click::tests::plugin_preview(library, "release-tools");
    queue_from(view, vec![preview], offers, false, cx);
}

fn queue_from(
    view: &gpui::Entity<crate::shell::desktop_shell::KitlingDesktop>,
    previews: Vec<runtime::sources::GitPreview>,
    offers: Vec<PluginOffer>,
    opens_sheet: bool,
    cx: &mut gpui::VisualTestContext,
) {
    view.update_in(cx, |view, window, cx| {
        view.library.update(cx, |library, cx| {
            let mut queue = PluginQueue {
                opens_sheet,
                ..PluginQueue::new(offers, Vec::new())
            };
            for git in previews {
                let (plugin, _) = queue
                    .begin_read()
                    .unwrap_or_else(|| panic!("a plugin waits"));
                let install = super::super::one_click::GitInstall {
                    git,
                    request: None,
                    plugin: Some(crate::routes::library::git_sheet_preview::PluginRef {
                        marketplace: crate::routes::discover::discover_picks::tests::marketplace(1),
                        plugin: domain::upstream::UpstreamName::parse(&plugin.name())
                            .unwrap_or_else(|error| panic!("{error}")),
                        flags: Vec::new(),
                    }),
                }
                .read_install();
                queue.read_done(install);
            }
            library.begin_plugin_queue(queue, window, cx);
        });
    });
    settle_library(cx);
}

fn notices(cx: &mut gpui::VisualTestContext) -> usize {
    cx.update(|window, cx| gpui_component::WindowExt::notifications(window, cx).len())
}

fn click(cx: &mut gpui::VisualTestContext, id: impl Into<gpui::ElementId>) {
    let id = id.into();
    let bounds = cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
        desktop_ui::rendered_node(window, id).bounds()
    });
    cx.simulate_click(bounds.center(), gpui::Modifiers::default());
    settle_library(cx);
}

fn label(cx: &mut gpui::VisualTestContext, id: impl Into<gpui::ElementId>) -> Option<String> {
    let id = id.into();
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
        desktop_ui::rendered_node(window, id)
            .label()
            .map(str::to_owned)
    })
}

/// A queue asks about a plugin's permission once, in the dialog adding opens, and waits
/// for it; Return adds with Allow off, so the field is declined rather than left waiting on
/// the skill. Once the queue ends it says so once, in one notification.
#[gpui::test]
fn the_queue_asks_once_then_says_how_it_went(cx: &mut gpui::TestAppContext) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (view, cx) = open_library(cx, &library);
    queue_with_release_tools(&view, &library, vec![offer("release-tools")], cx);
    assert!(
        view.read_with(cx, |view, cx| view.library.read(cx).plugin_queue.is_some()),
        "the queue waits for the answer"
    );
    assert!(
        view.read_with(cx, |view, cx| view.library.read(cx).sheet_open(cx)),
        "the plugin's permission asks"
    );
    cx.simulate_keystrokes("enter");
    settle_library(cx);
    assert!(
        view.read_with(cx, |view, cx| !view.library.read(cx).sheet_open(cx)),
        "Return adds and closes the dialog"
    );
    assert!(
        view.read_with(cx, |view, cx| view.library.read(cx).plugin_queue.is_none()),
        "the queue ended"
    );
    let waiting = view.read_with(cx, |view, cx| {
        view.library
            .read(cx)
            .requests()
            .read(cx)
            .has_waiting_files()
    });
    assert!(
        !waiting,
        "the plugin's permission field is declined, so nothing waits on it"
    );
    assert_eq!(notices(cx), 1, "the queue says how it went once");
    assert!(!cx.has_pending_prompt(), "nothing asks to uninstall");
}

/// A queue of two where one plugin can't come over says so once, in one summary sheet
/// naming it and why, never in a notification per plugin; Try again brings over only that
/// one.
#[gpui::test]
fn a_failed_plugin_is_said_once_in_the_summary_and_tried_again_alone(
    cx: &mut gpui::TestAppContext,
) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (view, cx) = open_library(cx, &library);
    // Without the app's git the second plugin's marketplace can't be read.
    queue_with_release_tools(
        &view,
        &library,
        vec![offer("release-tools"), offer("missing")],
        cx,
    );
    cx.simulate_keystrokes("enter");
    settle_library(cx);
    assert!(
        view.read_with(cx, |view, cx| view.library.read(cx).plugin_queue.is_none()),
        "the queue ended"
    );
    assert_eq!(notices(cx), 0, "no notification per plugin");
    assert!(
        view.read_with(cx, |view, cx| view
            .library
            .read(cx)
            .sheet_dialogs()
            .read(cx)
            .dialog(crate::routes::library::sheet_dialogs::Sheet::QueueSummary)
            .is_some()),
        "one summary sheet opens"
    );
    assert!(!cx.has_pending_prompt(), "nothing asks to uninstall");
    assert_eq!(
        label(cx, "queue-summary-line").as_deref(),
        Some("Added 1 of 2 · 1 couldn't be added")
    );
    assert_eq!(
        label(cx, ("queue-summary-failure", 0usize)).as_deref(),
        Some("missing: Couldn't find this plugin")
    );
    click(cx, "queue-summary-retry");
    // Only the failed plugin is tried again; it fails again at once, and the summary still
    // counts the one that came over before.
    assert_eq!(
        label(cx, "queue-summary-line").as_deref(),
        Some("Added 1 of 2 · 1 couldn't be added")
    );
    assert_eq!(
        label(cx, ("queue-summary-added-plugin", 0usize)).as_deref(),
        Some("release-tools: Added")
    );
    assert_eq!(notices(cx), 0);
    click(cx, "queue-summary-close");
    assert!(
        view.read_with(cx, |view, cx| !view.library.read(cx).sheet_open(cx)),
        "Close closes the summary"
    );
}

const THEIRS: &str = "---\nname: review\ndescription: Theirs.\n---\n# Theirs\n";

/// A Library with the person's own `review`, and a queue of review-kit (which brings
/// another `review`, answered Replace) and a plugin whose marketplace can't be read.
/// Returns the person's `review`.
fn queue_replacing_mine<'a>(
    library: &TempLibrary,
    cx: &'a mut gpui::TestAppContext,
) -> (
    domain::identifiers::ResourceId,
    gpui::Entity<crate::shell::desktop_shell::KitlingDesktop>,
    &'a mut gpui::VisualTestContext,
) {
    use super::super::one_click::tests::{plugin_with, preview_of};
    let mine = library
        .create_skill("review", "# Mine\n")
        .unwrap_or_else(|error| panic!("{error}"));
    let preview = preview_of(
        library,
        plugin_with("review-kit", &[("skills/review/SKILL.md", THEIRS, false)]),
    );
    let (view, cx) = open_library(cx, library);
    queue_from(
        &view,
        vec![preview],
        vec![offer("review-kit"), offer("missing")],
        false,
        cx,
    );
    click(cx, ("install-questions-clash-option", 1usize));
    click(cx, "install-questions-add");
    assert!(
        view.read_with(cx, |view, cx| view.library.read(cx).plugin_queue.is_none()),
        "the queue ended"
    );
    (mine, view, cx)
}

fn content_of(library: &TempLibrary, name: &str) -> Option<String> {
    storage::library_store::LibraryStore::open(library.path())
        .and_then(|mut store| store.authoritative_snapshot())
        .unwrap_or_else(|error| panic!("{error}"))
        .resources
        .into_iter()
        .find(|resource| resource.name == name)
        .map(|resource| resource.entrypoint_content.clone())
}

fn queue_of_two_clashing<'a>(
    library: &TempLibrary,
    cx: &'a mut gpui::TestAppContext,
) -> (
    gpui::Entity<crate::shell::desktop_shell::KitlingDesktop>,
    &'a mut gpui::VisualTestContext,
) {
    use super::super::one_click::tests::{plugin_with, preview_of};
    for name in ["review", "notes"] {
        library
            .create_skill(name, "# Mine\n")
            .unwrap_or_else(|error| panic!("{error}"));
    }
    let notes = "---\nname: notes\ndescription: Theirs.\n---\n# Theirs\n";
    let previews = vec![
        preview_of(
            library,
            plugin_with("review-kit", &[("skills/review/SKILL.md", THEIRS, false)]),
        ),
        preview_of(
            library,
            plugin_with("notes-kit", &[("skills/notes/SKILL.md", notes, false)]),
        ),
    ];
    let (view, cx) = open_library(cx, library);
    queue_from(
        &view,
        previews,
        vec![offer("review-kit"), offer("notes-kit")],
        false,
        cx,
    );
    (view, cx)
}

fn asking(
    view: &gpui::Entity<crate::shell::desktop_shell::KitlingDesktop>,
    cx: &gpui::VisualTestContext,
) -> bool {
    view.read_with(cx, |view, cx| {
        view.library
            .read(cx)
            .sheet_dialogs()
            .read(cx)
            .dialog(crate::routes::library::sheet_dialogs::Sheet::InstallQuestions)
            .is_some()
    })
}

#[gpui::test]
fn a_queue_asks_every_plugins_questions_in_one_sheet(cx: &mut gpui::TestAppContext) {
    use crate::test_harness::dialog_layers;
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (view, cx) = queue_of_two_clashing(&library, cx);
    assert!(asking(&view, cx), "the questions ask");
    assert_eq!(dialog_layers(cx), 1, "one sheet asks for both plugins");
    assert_eq!(
        label(cx, ("install-questions-plugin-heading", 0usize)).as_deref(),
        Some("review-kit")
    );
    assert_eq!(
        label(cx, ("install-questions-plugin-heading", 1usize)).as_deref(),
        Some("notes-kit")
    );
    assert!(content_of(&library, "review").is_some_and(|content| content.contains("Mine")));
    // Replace on review-kit's review and on notes-kit's notes.
    click(cx, ("install-questions-clash-option", 1usize));
    click(cx, ("install-questions-clash-option", 3usize));
    click(cx, "install-questions-add");
    assert!(!asking(&view, cx), "Add closes the sheet");
    assert_eq!(dialog_layers(cx), 0, "nothing else asks");
    assert!(
        view.read_with(cx, |view, cx| view.library.read(cx).plugin_queue.is_none()),
        "the queue ended"
    );
    for name in ["review", "notes"] {
        let content = content_of(&library, name).unwrap_or_default();
        assert!(content.contains("Theirs"), "{name}: {content}");
    }
    assert_eq!(notices(cx), 1, "the queue says how it went once");
}

#[gpui::test]
fn a_clash_between_two_plugins_in_a_batch_is_asked_once(cx: &mut gpui::TestAppContext) {
    use super::super::one_click::tests::{plugin_with, preview_of};
    use crate::test_harness::dialog_layers;
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let tools = "---\nname: review\ndescription: Tools'.\n---\n# Tools'\n";
    let lint = "---\nname: lint\ndescription: Lint.\n---\n# Lint\n";
    let previews = vec![
        preview_of(
            &library,
            plugin_with("review-kit", &[("skills/review/SKILL.md", THEIRS, false)]),
        ),
        preview_of(
            &library,
            plugin_with(
                "review-tools",
                &[
                    ("skills/review/SKILL.md", tools, false),
                    ("skills/lint/SKILL.md", lint, false),
                ],
            ),
        ),
    ];
    let (view, cx) = open_library(cx, &library);
    queue_from(
        &view,
        previews,
        vec![offer("review-kit"), offer("review-tools")],
        false,
        cx,
    );
    assert_eq!(dialog_layers(cx), 1, "one sheet asks");
    assert_eq!(
        label(cx, ("install-questions-shared", 0usize)).as_deref(),
        Some("review"),
        "review is asked once"
    );
    assert_eq!(
        label(cx, ("install-questions-shared-option", 1usize)).as_deref(),
        Some("From review-tools")
    );
    let drawn = |cx: &mut gpui::VisualTestContext, id: gpui::ElementId| {
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            gpui_base::test_support::find(window, &[], &id).is_some()
        })
    };
    assert!(
        !drawn(cx, ("install-questions-shared", 1usize).into()),
        "one question for one name"
    );
    assert!(
        !drawn(cx, ("install-questions-plugin", 0usize).into()),
        "neither plugin asks anything of its own"
    );
    click(cx, ("install-questions-shared-option", 1usize));
    click(cx, "install-questions-add");
    assert!(!asking(&view, cx), "Add closes the sheet");
    assert!(content_of(&library, "review").is_some_and(|content| content.contains("Tools'")));
    assert!(
        content_of(&library, "lint").is_some(),
        "review-tools adds the rest"
    );
    assert_eq!(notices(cx), 1, "the queue says how it went once");
}

#[gpui::test]
fn cancel_in_the_batch_sheet_installs_nothing(cx: &mut gpui::TestAppContext) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (view, cx) = queue_of_two_clashing(&library, cx);
    assert!(asking(&view, cx), "the questions ask");
    click(cx, ("install-questions-clash-option", 1usize));
    click(cx, "install-questions-cancel");
    assert!(!asking(&view, cx), "Cancel closes the sheet");
    assert!(
        view.read_with(cx, |view, cx| view.library.read(cx).plugin_queue.is_none()),
        "the queue ended"
    );
    for name in ["review", "notes"] {
        let content = content_of(&library, name).unwrap_or_default();
        assert!(content.contains("Mine"), "{name}: {content}");
    }
    assert!(
        view.read_with(cx, |view, cx| view
            .library
            .read(cx)
            .sources()
            .read(cx)
            .statuses()
            .is_empty()),
        "no plugin was added"
    );
    assert_eq!(notices(cx), 0);
}

fn assert_mine_is_back(
    library: &TempLibrary,
    mine: &domain::identifiers::ResourceId,
    view: &gpui::Entity<crate::shell::desktop_shell::KitlingDesktop>,
    cx: &gpui::VisualTestContext,
) {
    let content = storage::library_store::LibraryStore::open(library.path())
        .and_then(|mut store| store.authoritative_snapshot())
        .unwrap_or_else(|error| panic!("{error}"))
        .resources
        .into_iter()
        .find(|resource| resource.id == *mine)
        .map_or_else(
            || panic!("no review"),
            |resource| resource.entrypoint_content.clone(),
        );
    assert!(content.contains("Mine"), "{content}");
    let updates = view.read_with(cx, |view, cx| {
        view.library
            .read(cx)
            .sources()
            .read(cx)
            .for_resource(mine)
            .and_then(|status| status.updates_of(mine))
    });
    assert_eq!(
        updates,
        Some(engine::upstream::FollowState::Paused(
            engine::upstream::PauseReason::WentBack
        )),
        "going back pauses the skill's updates"
    );
}

#[gpui::test]
fn the_summary_sheet_offers_undo_replace(cx: &mut gpui::TestAppContext) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (mine, view, cx) = queue_replacing_mine(&library, cx);
    assert_eq!(
        label(cx, "queue-summary-line").as_deref(),
        Some("Added 1 of 2 · 1 couldn't be added · review replaced")
    );
    assert_eq!(
        label(cx, "queue-summary-undo-replace").as_deref(),
        Some(super::super::one_click::UNDO_REPLACE)
    );
    click(cx, "queue-summary-undo-replace");
    assert_mine_is_back(&library, &mine, &view, cx);
    assert_eq!(
        label(cx, "queue-summary-undo-state").as_deref(),
        Some("your review is back")
    );
    let still_offered = cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
        gpui_base::test_support::find(
            window,
            &[],
            &gpui::ElementId::from("queue-summary-undo-replace"),
        )
        .is_some()
    });
    assert!(!still_offered, "Undo replace is done");
}
