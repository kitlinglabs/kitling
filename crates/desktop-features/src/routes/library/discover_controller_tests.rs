use super::*;
use crate::routes::discover::discover_picks::{PicksRefresh, ResultInstall};
use domain::catalog::CatalogKeys;
use gpui::{TestAppContext, VisualTestContext};
use runtime::catalog::{CatalogConfig, CatalogTransport, FetchError, FetchLimits};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Counts fetches; answers offline.
#[derive(Default)]
struct Counting(AtomicUsize);

impl CatalogTransport for Counting {
    fn open(&self, _: &str, _: FetchLimits) -> Result<Box<dyn std::io::Read + Send>, FetchError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Err(FetchError::Offline("test".into()))
    }
}

/// Installs a catalog service over `transport`, with a test key so a refresh asks the host.
fn serve(cx: &TestAppContext, transport: Arc<dyn CatalogTransport>) {
    let keys = CatalogKeys {
        primary: domain::catalog::public_key_of(&[0x11; 32]).ok(),
        backup: None,
    };
    serve_with(cx, transport, keys);
}

fn serve_with(cx: &TestAppContext, transport: Arc<dyn CatalogTransport>, keys: CatalogKeys) {
    cx.update(|cx| {
        cx.set_global(CatalogService::new(
            CatalogConfig {
                keys,
                bundled: Vec::new(),
                directory: None,
                url: "https://catalog.test/kitling-catalog.json".into(),
            },
            transport,
        ));
    });
}

/// A window whose first layer is a Root (sheets open as dialogs) and a controller with no
/// Library attached.
fn controller(
    cx: &mut TestAppContext,
) -> (Entity<LibrarySessionController>, &mut VisualTestContext) {
    cx.update(gpui_component::init);
    let (_, cx) = cx.add_window_view(|window, cx| {
        let empty = cx.new(|_| gpui::Empty);
        gpui_component::Root::new(empty, window, cx)
    });
    let controller = cx.update(LibrarySessionController::unattached);
    (controller, cx)
}

/// A build with no catalog keys asks no host, so the page never calls a placeholder host
/// "Offline".
#[gpui::test]
fn a_build_with_no_keys_never_says_offline(cx: &mut TestAppContext) {
    let transport = Arc::new(Counting::default());
    serve_with(
        cx,
        transport.clone(),
        CatalogKeys {
            primary: None,
            backup: None,
        },
    );
    let (controller, cx) = controller(cx);
    controller.update(cx, |controller, cx| controller.show_discover(true, cx));
    cx.run_until_parked();
    assert_eq!(transport.0.load(Ordering::SeqCst), 0, "nothing was asked");
    let picks = controller.read_with(cx, |controller, _| controller.discover_picks().clone());
    picks.read_with(cx, |picks, _| {
        assert_eq!(picks.refresh_state(), PicksRefresh::Idle);
        assert!(picks.catalog_empty());
    });
}

/// With automatic checks off, opening Discover reads the picks offline and fetches nothing;
/// ⟳ (refresh) fetches. With them on, the first visit fetches once.
#[gpui::test]
fn the_first_refresh_follows_automatic_checks(cx: &mut TestAppContext) {
    let transport = Arc::new(Counting::default());
    let fetches = || transport.0.load(Ordering::SeqCst);
    serve(cx, transport.clone());
    let (controller, cx) = controller(cx);
    controller.update(cx, |controller, cx| controller.show_discover(false, cx));
    cx.run_until_parked();
    let picks = controller.read_with(cx, |controller, _| controller.discover_picks().clone());
    assert!(picks.read_with(cx, |picks, _| picks.loaded()));
    assert_eq!(
        fetches(),
        0,
        "automatic checks off: no fetch on the first visit"
    );

    controller.update(cx, |controller, cx| controller.refresh_picks(cx));
    cx.run_until_parked();
    assert_eq!(fetches(), 1, "the refresh control fetches");

    let automatic = cx.update(LibrarySessionController::unattached);
    automatic.update(cx, |controller, cx| controller.show_discover(true, cx));
    cx.run_until_parked();
    assert_eq!(fetches(), 2, "automatic checks on: the first visit fetches");
}

/// A refresh still waiting to show its spinner holds the picks weakly: closing the window
/// (dropping the controller) releases them at once, so the app exits with no leaked handle.
#[gpui::test]
fn a_pending_refresh_does_not_keep_the_picks_alive(cx: &mut TestAppContext) {
    serve(cx, Arc::new(Counting::default()));
    let (controller, cx) = controller(cx);
    controller.update(cx, |controller, cx| controller.show_discover(true, cx));
    cx.run_until_parked();
    let picks = controller.read_with(cx, |controller, _| controller.discover_picks().downgrade());
    controller.update(cx, |controller, cx| controller.refresh_picks(cx));
    drop(controller);
    cx.run_until_parked();
    assert!(
        picks.upgrade().is_none(),
        "the spinner timer still holds the picks"
    );
}

/// A repository discovery found is fetched with none of the user's authority (anonymous,
/// as the Phase 6 previews from outside the app), keeping the app's own wait and fetch
/// limits; a typed address keeps the user's.
#[test]
fn a_discovered_repository_is_fetched_anonymously() {
    let never = AtomicBool::new(false);
    let discovered = DISCOVERED_FETCH.caller(&never);
    let app = runtime::git::sources::Caller::app(&never);
    assert!(discovered.anonymous);
    assert_eq!(discovered.wait, app.wait);
    assert_eq!(discovered.fetch_timeout, app.fetch_timeout);
    assert!(!FetchAuthority::User.caller(&never).anonymous);
}

fn install(owner: &str) -> RepositoryInstall {
    RepositoryInstall {
        key: format!("github-{owner}/skills"),
        source: domain::upstream::ProposedSource::parse(
            &format!("https://github.com/{owner}/skills"),
            None,
            None,
        )
        .unwrap_or_else(|error| panic!("{error}")),
        flags: Vec::new(),
    }
}

/// Install on a repository result starts the fetch at once (Install shows busy) and opens no
/// Add from Git sheet; a fetch that fails shows on the result with one recovery.
#[gpui::test]
fn install_on_a_result_fetches_without_a_sheet_and_fails_inline(cx: &mut TestAppContext) {
    use crate::test_harness::{TempLibrary, open_library};
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (view, cx) = open_library(cx, &library);
    let controller = view.read_with(cx, |view, _| view.library.clone());
    let picks = controller.read_with(cx, |controller, _| controller.discover_picks().clone());
    let first = install("acme");
    cx.update(|window, cx| {
        controller.update(cx, |controller, cx| {
            controller.install_discovered_repository(&first, window, cx);
        });
    });
    assert!(
        matches!(
            picks.read_with(cx, |picks, _| picks.install().cloned()),
            Some(ResultInstall::Fetching { key, .. }) if key == first.key
        ),
        "the fetch started: Install is busy"
    );
    let sheet = |cx: &mut VisualTestContext| {
        controller.read_with(cx, |controller, cx| {
            controller.add_from_git_view.is_some() || controller.sheet_open(cx)
        })
    };
    assert!(!sheet(cx), "no Add from Git sheet opens");
    cx.run_until_parked();
    assert!(!sheet(cx));
    assert!(matches!(
        picks.read_with(cx, |picks, _| picks.install().cloned()),
        Some(ResultInstall::Failed { key, recovery: Some(_), .. }) if key == first.key
    ));
}

/// With no Library open, Install on a repository result fetches nothing and opens no sheet: it
/// fails at once on the result, saying a Library comes first, with Choose Library (Try again
/// could not succeed).
#[gpui::test]
fn install_with_no_library_open_says_choose_a_library_first(cx: &mut TestAppContext) {
    let (controller, cx) = controller(cx);
    // Install goes straight on to choosing a Library, as File > Choose Library does.
    let chosen = std::rc::Rc::new(std::cell::Cell::new(0));
    let seen = chosen.clone();
    cx.update(|_, cx| {
        cx.on_action(move |_: &crate::actions::ChooseLibrary, _| seen.set(seen.get() + 1));
    });
    let picks = controller.read_with(cx, |controller, _| controller.discover_picks().clone());
    let result = install("acme");
    cx.update(|window, cx| {
        controller.update(cx, |controller, cx| {
            controller.install_discovered_repository(&result, window, cx);
        });
    });
    assert_eq!(
        picks.read_with(cx, |picks, _| picks.install().cloned()),
        Some(ResultInstall::Failed {
            key: result.key.clone(),
            message: NO_LIBRARY_TO_INSTALL.to_owned(),
            recovery: Some(Recovery::ChooseLibrary),
        }),
        "no fetch starts without a Library"
    );
    cx.run_until_parked();
    assert_eq!(chosen.get(), 1, "Install asks for a Library at once");
    assert!(!controller.read_with(cx, |controller, cx| {
        controller.add_from_git_view.is_some() || controller.sheet_open(cx)
    }));
    assert!(matches!(
        picks.read_with(cx, |picks, _| picks.install().cloned()),
        Some(ResultInstall::Failed { message, .. }) if message == NO_LIBRARY_TO_INSTALL
    ));
}

/// Install on a result, then a search that leaves it, then Install on another result: the
/// first fetch answers while the second runs. Its answer neither ends the second fetch nor
/// shows; only the second fetch's own answer does.
#[gpui::test]
fn an_install_the_page_left_does_not_end_the_next_one(cx: &mut TestAppContext) {
    use crate::test_harness::{TempLibrary, open_library};
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (view, cx) = open_library(cx, &library);
    let controller = view.read_with(cx, |view, _| view.library.clone());
    let picks = controller.read_with(cx, |controller, _| controller.discover_picks().clone());
    let (left, next) = (install("acme"), install("globex"));
    let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let record = std::rc::Rc::clone(&seen);
    let _subscription = cx.update(|_, cx| {
        cx.observe(&picks, move |picks, cx| {
            record.borrow_mut().push(picks.read(cx).install().cloned());
        })
    });
    cx.update(|window, cx| {
        controller.update(cx, |controller, cx| {
            controller.install_discovered_repository(&left, window, cx);
            controller
                .discover_picks()
                .clone()
                .update(cx, |picks, cx| picks.set_query("globex", cx));
            controller.install_discovered_repository(&next, window, cx);
        });
    });
    assert!(matches!(
        picks.read_with(cx, |picks, _| picks.install().cloned()),
        Some(ResultInstall::Fetching { key, .. }) if key == next.key
    ));
    cx.run_until_parked();

    assert!(
        !seen.borrow().iter().any(|install| matches!(
            install,
            Some(ResultInstall::Failed { key, .. }) if *key == left.key
        )),
        "the left result's answer showed, ending the next fetch: {:?}",
        seen.borrow()
    );
    assert!(matches!(
        picks.read_with(cx, |picks, _| picks.install().cloned()),
        Some(ResultInstall::Failed { key, .. }) if key == next.key
    ));
}

/// A plugin of a marketplace discovery found is fetched anonymously (its marketplace was
/// read so); a plugin of a marketplace the user added keeps the user's authority.
#[test]
fn a_plugin_of_a_discovered_marketplace_is_fetched_anonymously() {
    use crate::routes::library::git_sheet_preview::PluginRef;
    let plugin = |anonymous: bool| {
        let mut marketplace =
            (*crate::routes::discover::discover_picks::tests::marketplace(1)).clone();
        marketplace.anonymous = anonymous;
        PluginRef {
            marketplace: Arc::new(marketplace),
            plugin: domain::upstream::UpstreamName::parse("tool-0")
                .unwrap_or_else(|error| panic!("{error}")),
            flags: Vec::new(),
        }
    };
    assert_eq!(plugin(true).authority(), DISCOVERED_FETCH);
    assert_eq!(plugin(false).authority(), FetchAuthority::User);
}

/// Add from Git filled in from a flagged result (its recovery) shows the result's flags
/// beside the URL and fetches anonymously, while the URL names that repository (another
/// spelling or folder of it included); another URL drops both.
#[gpui::test]
fn add_from_git_filled_in_from_a_result_keeps_its_flags(cx: &mut TestAppContext) {
    /// Draws the window's open dialog, as the app window does.
    struct Dialogs;
    impl gpui::Render for Dialogs {
        fn render(
            &mut self,
            window: &mut Window,
            cx: &mut Context<Self>,
        ) -> impl gpui::IntoElement {
            gpui::ParentElement::children(
                gpui::div(),
                gpui_component::Root::render_dialog_layer(window, cx),
            )
        }
    }
    cx.update(gpui_component::init);
    let (_, cx) = cx.add_window_view(|window, cx| {
        let dialogs = cx.new(|_| Dialogs);
        gpui_component::Root::new(dialogs, window, cx)
    });
    let controller = cx.update(LibrarySessionController::unattached);
    let mut result = install("anthrop1cs");
    result.flags = vec![engine::marketplace::CatalogFlag::LookalikeOwner {
        known: "anthropics".into(),
    }];
    cx.update(|window, cx| {
        controller.update(cx, |controller, cx| {
            controller.open_add_from_git_at(&result, window, cx);
        });
    });
    let sheet = controller.read_with(cx, |controller, _| controller.add_from_git.clone());
    assert_eq!(
        sheet.read_with(cx, |sheet, _| sheet
            .discovered_at("https://GitHub.com/anthrop1cs/skills.git")
            .map(|discovered| discovered.flags.clone())),
        Some(result.flags.clone())
    );
    assert!(sheet.read_with(cx, |sheet, _| {
        sheet
            .discovered_at("https://github.com/acme/skills")
            .is_none()
    }));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let pill = |cx: &mut VisualTestContext| {
        cx.update(|window, _| {
            desktop_ui::rendered_node(
                window,
                gpui::SharedString::from("add-from-git-url-flag-0-pill"),
            )
            .description()
            .map(str::to_owned)
        })
    };
    assert_eq!(pill(cx).as_deref(), Some("Owner looks like anthropics"));
    let view = controller
        .read_with(cx, |controller, _| controller.add_from_git_view.clone())
        .unwrap_or_else(|| panic!("Add from Git is open"));
    cx.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.set_url("https://github.com/acme/skills", window, cx);
        });
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        cx.update(|window, _| gpui_base::test_support::find(
            window,
            &[],
            &gpui::ElementId::from(gpui::SharedString::from("add-from-git-url-flag-0-pill")),
        )
        .is_none()),
        "another repository: no flags"
    );
}

/// A repository fetch is not one subscription's work. With no `git` installed it answers
/// "unsupported" at once, after the re-open, and that answer alone ends Install's busy state.
#[gpui::test]
fn a_repository_fetch_answered_after_a_reopen_ends(cx: &mut TestAppContext) {
    use crate::test_harness::{TempLibrary, open_library, settle_library};
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (view, cx) = open_library(cx, &library);
    view.update_in(cx, |view, window, cx| {
        view.library.update(cx, |library, cx| {
            library.install_discovered_repository(&install("acme"), window, cx);
            library.open_library(window, cx);
        });
    });
    settle_library(cx);
    assert!(
        matches!(
            view.read_with(cx, |view, cx| {
                view.library
                    .read(cx)
                    .discover_picks()
                    .read(cx)
                    .install()
                    .cloned()
            }),
            Some(ResultInstall::Failed { .. })
        ),
        "Install stayed busy after its fetch answered, so every later Install refuses"
    );
}

/// The fetch's Library is gone from the window: no failure of it shows in the new one.
#[gpui::test]
fn a_repository_fetch_answered_after_a_switch_does_not_reach_the_new_library(
    cx: &mut TestAppContext,
) {
    use crate::test_harness::{TempLibrary, open_library, settle_library};
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let other = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (view, cx) = open_library(cx, &library);
    view.update_in(cx, |view, window, cx| {
        view.library.update(cx, |library, cx| {
            library.install_discovered_repository(&install("acme"), window, cx);
        });
        view.switch_to_library(other.path(), window, cx);
    });
    settle_library(cx);
    assert_eq!(
        view.read_with(cx, |view, cx| {
            view.library
                .read(cx)
                .discover_picks()
                .read(cx)
                .install()
                .cloned()
        }),
        None,
        "the new Library shows the old fetch's failure"
    );
}

/// Without a catalog service (none installed, or it could not start), Discover never waits
/// forever: the first load fails at once with Retry, and Retry loads the picks once a service
/// is there.
#[gpui::test]
fn without_a_catalog_service_the_first_load_fails_with_retry(cx: &mut TestAppContext) {
    let (controller, cx) = controller(cx);
    controller.update(cx, |controller, cx| controller.show_discover(false, cx));
    cx.run_until_parked();
    let picks = controller.read_with(cx, |controller, _| controller.discover_picks().clone());
    picks.read_with(cx, |picks, _| {
        assert!(!picks.loaded());
        assert_eq!(
            picks.refresh_state(),
            PicksRefresh::Failed,
            "the page says the picks couldn't load instead of loading forever"
        );
    });

    let transport = Arc::new(Counting::default());
    serve(cx, transport);
    controller.update(cx, |controller, cx| controller.refresh_picks(cx));
    cx.run_until_parked();
    picks.read_with(cx, |picks, _| {
        assert!(picks.loaded(), "Retry read the picks");
        assert_ne!(picks.refresh_state(), PicksRefresh::Failed);
    });
}
