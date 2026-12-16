use super::{InstallEnd, PluginQueue};
use crate::routes::discover::discover_presenters::{PLUGIN_UNAVAILABLE, PluginOffer};
use crate::routes::discover::install::install_questions_view::ReviewSheet;
use crate::test_harness::{
    TempLibrary, click, drawn, label_of, notice_count, open_library, redraw, settle_library,
};
use domain::harness::HarnessId;

fn offer(plugin: &str) -> PluginOffer {
    PluginOffer {
        plugin: plugin.into(),
        repository: "kitling.invalid/acme/plugins".into(),
        declared_by: vec![HarnessId::ClaudeCode],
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
        "Added 2 of 5 (1 in part), 2 couldn't be added"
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
        "Added 1 of 3, 1 kept yours, 1 couldn't be added"
    );

    let mut retry = PluginQueue::retrying(&first, Vec::new());
    let (offer, _) = retry
        .begin_read()
        .unwrap_or_else(|| panic!("the failed plugin waits"));
    assert_eq!(offer.name(), "failed");
    retry.ended(installed(false));
    assert!(retry.begin_read().is_none(), "only the failed one is tried");
    let summary = retry.summary();
    assert_eq!(summary.line(), "Added 2 of 3 (1 in part), 1 kept yours");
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
            library
                .install()
                .clone()
                .update(cx, |flow, cx| flow.begin_plugin_queue(queue, window, cx));
        });
    });
    settle_library(cx);
    // Nothing came over, so the one summary sheet names each and why.
    let failed = (0..4usize)
        .map(|index| label_of(("queue-summary-failure", index), cx))
        .collect::<Vec<_>>();
    let needs_git = crate::routes::discover::install::install_sheet_presenters::NEEDS_GIT;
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
            library.install().clone().update(cx, |flow, cx| {
                flow.start_plugin_queue(vec![offer("one"), offer("two")], window, cx);
            });
        });
    });
    // Before the read answers: the sheet is open, reading the first plugin.
    assert_eq!(dialog_layers(cx), 1, "the review sheet opened at once");
    assert_eq!(
        label_of("review-sheet-reading", cx).as_deref(),
        Some("Reading 1 of 2 plugins…")
    );
    let sheet = view.read_with(cx, |view, cx| {
        view.library
            .read(cx)
            .install()
            .read(cx)
            .plugin_queue
            .as_ref()
            .and_then(|queue| queue.sheet.clone())
            .unwrap_or_else(|| panic!("the queue holds its sheet"))
    });
    cx.update(|window, cx| ReviewSheet::cancel(&sheet, window, cx));
    settle_library(cx);
    assert_eq!(dialog_layers(cx), 0, "Cancel closed the sheet");
    assert_eq!(notice_count(cx), 0, "a cancelled queue says nothing");
    assert!(
        view.read_with(cx, |view, cx| view
            .library
            .read(cx)
            .install()
            .read(cx)
            .plugin_queue
            .is_none()),
        "the queue stopped"
    );
}

#[gpui::test]
fn the_reading_sheet_asks_in_place(cx: &mut gpui::TestAppContext) {
    use crate::routes::discover::install::one_click_install::tests::{plugin_with, preview_of};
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
    assert!(!drawn("review-sheet-reading", cx), "no longer reading");
    assert!(
        label_of("install-questions-add", cx).is_some(),
        "the questions' own Add shows"
    );
    cx.simulate_keystrokes("enter");
    settle_library(cx);
    assert_eq!(dialog_layers(cx), 0, "Return added and closed the sheet");
    assert!(
        view.read_with(cx, |view, cx| view
            .library
            .read(cx)
            .install()
            .read(cx)
            .plugin_queue
            .is_none()),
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
            library.install().clone().update(cx, |flow, cx| {
                flow.start_plugin_queue(vec![offer("one"), offer("two")], window, cx);
            });
            assert!(
                library.install().read(cx).plugin_queue.is_some(),
                "the queue did not start"
            );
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
            .install()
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
            library.install().clone().update(cx, |flow, cx| {
                flow.show_plugin_picker(vec![offer("one")], Some("ember".into()), window, cx);
            });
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
        view.read_with(cx, |view, cx| view
            .library
            .read(cx)
            .install()
            .read(cx)
            .plugin_queue
            .is_none()),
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
    let preview = crate::routes::discover::install::one_click_install::tests::plugin_preview(
        library,
        "release-tools",
    );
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
                let install = crate::routes::discover::install::one_click_install::GitInstall {
                    git,
                    request: None,
                    plugin: Some(
                        crate::routes::discover::sources::git_sheet_preview::PluginRef {
                            marketplace:
                                crate::routes::discover::discover_picks::tests::marketplace(1),
                            plugin: domain::upstream::UpstreamName::parse(&plugin.name())
                                .unwrap_or_else(|error| panic!("{error}")),
                            flags: Vec::new(),
                        },
                    ),
                }
                .read_install();
                queue.read_done(install);
            }
            library
                .install()
                .clone()
                .update(cx, |flow, cx| flow.begin_plugin_queue(queue, window, cx));
        });
    });
    settle_library(cx);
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
        view.read_with(cx, |view, cx| view
            .library
            .read(cx)
            .install()
            .read(cx)
            .plugin_queue
            .is_some()),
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
        view.read_with(cx, |view, cx| view
            .library
            .read(cx)
            .install()
            .read(cx)
            .plugin_queue
            .is_none()),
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
    assert_eq!(notice_count(cx), 1, "the queue says how it went once");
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
        view.read_with(cx, |view, cx| view
            .library
            .read(cx)
            .install()
            .read(cx)
            .plugin_queue
            .is_none()),
        "the queue ended"
    );
    assert_eq!(notice_count(cx), 0, "no notification per plugin");
    assert!(
        view.read_with(cx, |view, cx| view
            .library
            .read(cx)
            .sheet_dialogs()
            .read(cx)
            .dialog(crate::shell::sheet_dialogs::Sheet::QueueSummary)
            .is_some()),
        "one summary sheet opens"
    );
    assert!(!cx.has_pending_prompt(), "nothing asks to uninstall");
    assert_eq!(
        label_of("queue-summary-line", cx).as_deref(),
        Some("Added 1 of 2, 1 couldn't be added")
    );
    assert_eq!(
        label_of(("queue-summary-failure", 0usize), cx).as_deref(),
        Some("missing: Couldn't find this plugin")
    );
    click("queue-summary-retry", cx);
    settle_library(cx);
    // Only the failed plugin is tried again; it fails again at once, and the summary still
    // counts the one that came over before.
    assert_eq!(
        label_of("queue-summary-line", cx).as_deref(),
        Some("Added 1 of 2, 1 couldn't be added")
    );
    assert_eq!(
        label_of(("queue-summary-added-plugin", 0usize), cx).as_deref(),
        Some("release-tools: Added")
    );
    assert_eq!(notice_count(cx), 0);
    click("queue-summary-close", cx);
    settle_library(cx);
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
    use crate::routes::discover::install::one_click_install::tests::{plugin_with, preview_of};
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
    click(("install-questions-clash-option", 1usize), cx);
    settle_library(cx);
    click("install-questions-add", cx);
    settle_library(cx);
    assert!(
        view.read_with(cx, |view, cx| view
            .library
            .read(cx)
            .install()
            .read(cx)
            .plugin_queue
            .is_none()),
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
    use crate::routes::discover::install::one_click_install::tests::{plugin_with, preview_of};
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
            .dialog(crate::shell::sheet_dialogs::Sheet::InstallQuestions)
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
        label_of(("install-questions-plugin-heading", 0usize), cx).as_deref(),
        Some("review-kit")
    );
    assert_eq!(
        label_of(("install-questions-plugin-heading", 1usize), cx).as_deref(),
        Some("notes-kit")
    );
    assert!(content_of(&library, "review").is_some_and(|content| content.contains("Mine")));
    // Replace on review-kit's review and on notes-kit's notes.
    click(("install-questions-clash-option", 1usize), cx);
    settle_library(cx);
    click(("install-questions-clash-option", 3usize), cx);
    settle_library(cx);
    click("install-questions-add", cx);
    settle_library(cx);
    assert!(!asking(&view, cx), "Add closes the sheet");
    assert_eq!(dialog_layers(cx), 0, "nothing else asks");
    assert!(
        view.read_with(cx, |view, cx| view
            .library
            .read(cx)
            .install()
            .read(cx)
            .plugin_queue
            .is_none()),
        "the queue ended"
    );
    for name in ["review", "notes"] {
        let content = content_of(&library, name).unwrap_or_default();
        assert!(content.contains("Theirs"), "{name}: {content}");
    }
    assert_eq!(notice_count(cx), 1, "the queue says how it went once");
}

#[gpui::test]
fn a_clash_between_two_plugins_in_a_batch_is_asked_once(cx: &mut gpui::TestAppContext) {
    use crate::routes::discover::install::one_click_install::tests::{plugin_with, preview_of};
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
        label_of(("install-questions-shared", 0usize), cx).as_deref(),
        Some("review"),
        "review is asked once"
    );
    assert_eq!(
        label_of(("install-questions-shared-option", 1usize), cx).as_deref(),
        Some("From review-tools")
    );
    assert!(
        !drawn(("install-questions-shared", 1usize), cx),
        "one question for one name"
    );
    assert!(
        !drawn(("install-questions-plugin", 0usize), cx),
        "neither plugin asks anything of its own"
    );
    click(("install-questions-shared-option", 1usize), cx);
    settle_library(cx);
    click("install-questions-add", cx);
    settle_library(cx);
    assert!(!asking(&view, cx), "Add closes the sheet");
    assert!(content_of(&library, "review").is_some_and(|content| content.contains("Tools'")));
    assert!(
        content_of(&library, "lint").is_some(),
        "review-tools adds the rest"
    );
    assert_eq!(notice_count(cx), 1, "the queue says how it went once");
}

#[gpui::test]
fn cancel_in_the_batch_sheet_installs_nothing(cx: &mut gpui::TestAppContext) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (view, cx) = queue_of_two_clashing(&library, cx);
    assert!(asking(&view, cx), "the questions ask");
    click(("install-questions-clash-option", 1usize), cx);
    settle_library(cx);
    click("install-questions-cancel", cx);
    settle_library(cx);
    assert!(!asking(&view, cx), "Cancel closes the sheet");
    assert!(
        view.read_with(cx, |view, cx| view
            .library
            .read(cx)
            .install()
            .read(cx)
            .plugin_queue
            .is_none()),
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
    assert_eq!(notice_count(cx), 0);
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
        label_of("queue-summary-line", cx).as_deref(),
        Some("Added 1 of 2, 1 couldn't be added, review replaced")
    );
    assert_eq!(
        label_of("queue-summary-undo-replace", cx).as_deref(),
        Some(crate::routes::discover::install::one_click_install::UNDO_REPLACE)
    );
    click("queue-summary-undo-replace", cx);
    settle_library(cx);
    assert_mine_is_back(&library, &mine, &view, cx);
    assert_eq!(
        label_of("queue-summary-undo-state", cx).as_deref(),
        Some("your review is back")
    );
    redraw(cx);
    let still_offered = cx.update(|window, _| {
        gpui_base::test_support::find(
            window,
            &[],
            &gpui::ElementId::from("queue-summary-undo-replace"),
        )
        .is_some()
    });
    assert!(!still_offered, "Undo replace is done");
}

/// A trusted Project whose committed settings declare unfollowed plugins shows a dismissible
/// banner that opens the picker; a Project with none shows no banner.
#[gpui::test]
fn project_team_plugins_banner_shows_only_when_offers_exist_and_dismisses(
    cx: &mut gpui::TestAppContext,
) {
    use crate::test_harness::{dialog_layers, install_harness_stub, open_library_at_home};
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    library
        .create_skill("Review", "# Review")
        .unwrap_or_else(|error| panic!("{error}"));
    let home = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
    std::fs::create_dir_all(home.path().join(".claude")).unwrap_or_else(|error| panic!("{error}"));
    std::fs::create_dir_all(home.path().join(".codex")).unwrap_or_else(|error| panic!("{error}"));
    install_harness_stub(home.path(), "claude");
    install_harness_stub(home.path(), "codex");
    let project_with_plugins = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
    std::fs::create_dir_all(project_with_plugins.path().join(".claude/skills/deploy"))
        .unwrap_or_else(|error| panic!("{error}"));
    std::fs::write(
        project_with_plugins
            .path()
            .join(".claude/skills/deploy/SKILL.md"),
        "---\nname: deploy\ndescription: Deploy the app\n---\n\n# Deploy\n",
    )
    .unwrap_or_else(|error| panic!("{error}"));
    std::fs::write(
        project_with_plugins.path().join(".claude/settings.json"),
        r#"{"extraKnownMarketplaces":{"acme":{"source":{"source":"github","repo":"acme/team-plugins"}}},"enabledPlugins":{"swift-tools@acme":true}}"#,
    )
    .unwrap_or_else(|error| panic!("{error}"));
    let empty_project = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));

    let (view, cx) = open_library_at_home(
        cx,
        &library,
        home.path(),
        [HarnessId::ClaudeCode, HarnessId::Codex],
    );

    let add_and_select = |path: &std::path::Path, cx: &mut gpui::VisualTestContext| {
        view.update_in(cx, |view, window, cx| {
            view.library.update(cx, |library, cx| {
                library.add_project_from_path(path, window, cx);
            });
        });
        settle_library(cx);
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(5));
        settle_library(cx);
    };

    add_and_select(empty_project.path(), cx);
    redraw(cx);
    let empty_has_banner = cx.update(|window, _| {
        gpui_base::test_support::find(
            window,
            &[],
            &gpui::ElementId::from("project-team-plugins-banner"),
        )
        .is_some()
    });
    assert!(
        !empty_has_banner,
        "a project with no declared plugins must not show the banner"
    );

    add_and_select(project_with_plugins.path(), cx);
    redraw(cx);
    assert_eq!(
        label_of("project-add-team-plugins", cx).as_deref(),
        Some("Add to Codex")
    );
    click("project-add-team-plugins", cx);
    settle_library(cx);
    assert_eq!(dialog_layers(cx), 1, "clicking Add opens the plugin picker");
    click("plugin-picker-cancel", cx);
    settle_library(cx);
    assert_eq!(dialog_layers(cx), 0, "Cancel closes the plugin picker");

    click("project-dismiss-team-plugins", cx);
    settle_library(cx);
    redraw(cx);
    let dismissed_banner = cx.update(|window, _| {
        gpui_base::test_support::find(
            window,
            &[],
            &gpui::ElementId::from("project-team-plugins-banner"),
        )
        .is_some()
    });
    assert!(!dismissed_banner, "Dismiss hides the project plugin banner");
}
