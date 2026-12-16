//! Settings routes observe the single preference writer: values and failures reach every
//! open route.

use std::sync::{Arc, Mutex};

use gpui::{AppContext as _, TestAppContext};
use runtime::preferences::AgentWritePolicy;

use crate::routes::settings::settings_route::SettingsRoute;
use crate::shell::navigation::SettingsPage;
use crate::test_harness::{
    TempLibrary, advance_past_every_retry, advance_quietly, click, drawn, fault, fault_in,
    open_library, settle_library,
};
use desktop_app::account_session::AccountRuntime;
use desktop_app::preference_writer::{
    PreferenceError, change_appearance, current_agent_writes, set_agent_writes_with,
};
use desktop_app::preferences::{AppearancePreferences, ThemePreference};
use desktop_app::verify_faults::{FaultAnswer, ReadFault};
use engine::commands::OperationKind;

fn dark(appearance: &mut AppearancePreferences) {
    appearance.theme = ThemePreference::Dark;
}

#[gpui::test]
fn already_open_settings_routes_receive_values_and_errors(cx: &mut TestAppContext) {
    let account = cx.update(AccountRuntime::shared);
    let first = cx.new(|cx| SettingsRoute::new(account.clone(), cx));
    let second = cx.new(|cx| SettingsRoute::new(account, cx));
    cx.update(|cx| {
        drop(change_appearance(dark, cx, |_| Ok(())));
        drop(change_appearance(dark, cx, |_| {
            Err("theme disk unavailable".into())
        }));
    });
    cx.run_until_parked();
    for route in [&first, &second] {
        route.read_with(cx, |settings, _| {
            assert_eq!(settings.preferences().theme, ThemePreference::Dark);
            assert_eq!(
                settings.preferences().theme_error.as_deref(),
                Some("theme disk unavailable")
            );
        });
    }
}

#[gpui::test]
fn agent_write_policy_is_persisted_by_the_background_writer(cx: &mut TestAppContext) {
    let account = cx.update(AccountRuntime::shared);
    let route = cx.new(|cx| SettingsRoute::new(account, cx));
    let saved = Arc::new(Mutex::new(Vec::new()));
    let recorder = Arc::clone(&saved);
    let result = cx.update(|cx| {
        let result = set_agent_writes_with(AgentWritePolicy::On, cx, move |policy| {
            recorder
                .lock()
                .map_err(|error| error.to_string())?
                .push(policy);
            Ok(())
        });
        assert_eq!(current_agent_writes(cx), (AgentWritePolicy::On, None));
        result
    });
    cx.run_until_parked();
    assert_eq!(cx.foreground_executor().block_test(result), Ok(()));
    assert_eq!(
        *saved
            .lock()
            .unwrap_or_else(|error| panic!("saved policies: {error}")),
        vec![AgentWritePolicy::On]
    );
    route.read_with(cx, |settings, _| {
        assert_eq!(settings.preferences().agent_writes, AgentWritePolicy::On);
    });

    cx.update(|cx| {
        drop(set_agent_writes_with(AgentWritePolicy::Off, cx, |_| {
            Err("disk unavailable".into())
        }));
    });
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(
            current_agent_writes(cx),
            (
                AgentWritePolicy::Off,
                Some(PreferenceError::Save("disk unavailable".into()))
            )
        );
    });
    route.read_with(cx, |settings, _| {
        assert_eq!(settings.preferences().agent_writes, AgentWritePolicy::Off);
        assert!(settings.preferences().agent_writes_error.is_some());
    });
}

#[gpui::test]
fn agent_eval_settings_are_persisted_by_the_background_writer(cx: &mut TestAppContext) {
    use desktop_app::preference_writer::{current_agent_evals, set_agent_evals_with};
    use runtime::preferences::{AgentEvalPolicy, AgentEvalSettings, AgentTranscriptPolicy};
    let account = cx.update(AccountRuntime::shared);
    let route = cx.new(|cx| SettingsRoute::new(account, cx));
    route.read_with(cx, |settings, _| {
        assert_eq!(
            settings.preferences().agent_evals,
            AgentEvalSettings::default(),
            "off until the user turns it on"
        );
    });
    let on = AgentEvalSettings {
        evals: AgentEvalPolicy::On,
        ..AgentEvalSettings::default()
    };
    let saved = Arc::new(Mutex::new(Vec::new()));
    let recorder = Arc::clone(&saved);
    let result = cx.update(|cx| {
        set_agent_evals_with(on, cx, move |settings| {
            recorder
                .lock()
                .map_err(|error| error.to_string())?
                .push(settings);
            Ok(())
        })
    });
    cx.run_until_parked();
    assert_eq!(cx.foreground_executor().block_test(result), Ok(()));
    assert_eq!(
        *saved
            .lock()
            .unwrap_or_else(|error| panic!("saved settings: {error}")),
        vec![on]
    );
    route.read_with(cx, |settings, _| {
        assert_eq!(settings.preferences().agent_evals, on);
    });

    let transcripts = AgentEvalSettings {
        transcripts: AgentTranscriptPolicy::On,
        ..on
    };
    cx.update(|cx| {
        drop(set_agent_evals_with(transcripts, cx, |_| {
            Err("disk unavailable".into())
        }));
    });
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(
            current_agent_evals(cx),
            (
                transcripts,
                Some(PreferenceError::Save("disk unavailable".into()))
            )
        );
    });
    route.read_with(cx, |settings, _| {
        assert_eq!(settings.preferences().agent_evals, transcripts);
        assert!(settings.preferences().agent_evals_error.is_some());
    });
}

/// The writer notifies for every preference it holds; a Settings route re-renders its views
/// only when a value or failure it shows changed.
#[gpui::test]
fn an_unchanged_preference_does_not_notify_the_route(cx: &mut TestAppContext) {
    let account = cx.update(AccountRuntime::shared);
    let route = cx.new(|cx| SettingsRoute::new(account, cx));
    let notified = std::rc::Rc::new(std::cell::Cell::new(0));
    let _counter = cx.update({
        let notified = notified.clone();
        |cx| cx.observe(&route, move |_, _| notified.set(notified.get() + 1))
    });
    let set = |policy: AgentWritePolicy, cx: &mut TestAppContext| {
        cx.update(|cx| drop(set_agent_writes_with(policy, cx, |_| Ok(()))));
        cx.run_until_parked();
    };
    let shown = route.read_with(cx, |route, _| route.preferences().agent_writes);
    let other = if shown == AgentWritePolicy::On {
        AgentWritePolicy::Off
    } else {
        AgentWritePolicy::On
    };
    set(other, cx);
    let after_first = notified.get();
    assert!(after_first > 0, "the policy changed");
    set(other, cx);
    assert_eq!(
        notified.get(),
        after_first,
        "the same policy again changes nothing shown"
    );
}

fn open_sources<'a>(
    cx: &'a mut TestAppContext,
    library: &TempLibrary,
) -> &'a mut gpui::VisualTestContext {
    let (shell, cx) = open_library(cx, library);
    shell.update_in(cx, |shell, window, cx| {
        shell.open_settings_page(SettingsPage::Sources, window, cx);
    });
    settle_library(cx);
    cx
}

/// A busy Library is asked again quietly: the page goes on loading, then shows what it read.
#[gpui::test]
fn busy_sources_are_read_again_quietly(cx: &mut TestAppContext) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let read = OperationKind::ReadUpstream;
    fault(&[ReadFault::new(read, FaultAnswer::Busy).times(3)], cx);
    let cx = open_sources(cx, &library);
    assert!(drawn("sources-loading", cx), "the first answer is busy");
    advance_quietly(&["sources-failed"], 40, cx);
    assert!(drawn("sources-empty-text", cx), "the page shows");
}

/// Sources still busy after every quiet retry are a failure, and Try again starts over.
#[gpui::test]
fn sources_busy_past_every_retry_offer_try_again(cx: &mut TestAppContext) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let read = OperationKind::ReadUpstream;
    fault(&[ReadFault::new(read, FaultAnswer::Busy)], cx);
    let cx = open_sources(cx, &library);
    advance_past_every_retry(cx);
    assert!(drawn("sources-failed", cx));

    fault_in(&[ReadFault::new(read, FaultAnswer::Busy).times(2)], cx);
    click("sources-retry", cx);
    advance_past_every_retry(cx);
    advance_quietly(&["sources-failed"], 1, cx);
    assert!(
        drawn("sources-empty-text", cx),
        "its busy answers are retried too"
    );
}

/// Sources that change while their read is in flight (for example from a startup maintenance
/// observation or mutation) are read again once that read returns, instead of leaving Settings
/// → Sources on its loading skeletons.
#[gpui::test]
fn sources_invalidated_while_loading_still_finish_loading(cx: &mut TestAppContext) {
    use desktop_app::library_queries::LibraryQueryKey;
    use desktop_app::query_state::QuerySnapshot;
    use desktop_app::supervisor::ApplicationSupervisor;
    use engine::upstream::UpstreamSourceStatus;

    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    library
        .create_skill("release-notes", "Notes")
        .unwrap_or_else(|error| panic!("{error}"));
    let (shell, cx) = open_library(cx, &library);
    shell.update_in(cx, |shell, window, cx| {
        shell.open_settings_page(SettingsPage::Sources, window, cx);
    });
    settle_library(cx);
    let requests = shell.read_with(cx, |shell, cx| {
        shell
            .library
            .read(cx)
            .session()
            .read(cx)
            .subscription()
            .map_or_else(
                || panic!("the Library is attached"),
                desktop_app::supervisor::LibrarySubscription::request_handle,
            )
    });
    let library_id = requests.library_id().clone();
    let handle = cx.update(|_, cx| cx.global::<ApplicationSupervisor>().handle());

    // The sources go stale and a read of them starts; they change again before it answers.
    handle.invalidate_sources_for_test(&library_id);
    cx.update(|_, cx| handle.request_sources(&library_id, cx));
    handle.invalidate_sources_for_test(&library_id);
    assert!(
        requests
            .snapshot::<Vec<UpstreamSourceStatus>>(&LibraryQueryKey::Sources)
            .is_some_and(|snapshot| matches!(snapshot, QuerySnapshot::Loading { .. })),
        "the read is in flight"
    );
    settle_library(cx);

    assert!(
        drawn("sources-empty-text", cx),
        "Settings → Sources must recover after an in-flight invalidation instead of staying stuck loading"
    );
    assert!(
        !drawn("sources-loading", cx),
        "loading skeletons must clear once the re-read finishes"
    );
}

/// Settings › General › Open files in offers Automatic and the editors on this Mac, and the choice
/// decides where every file opens; without a code editor there is nothing to choose.
#[gpui::test]
fn open_files_in_offers_the_installed_editors(cx: &mut TestAppContext) {
    use crate::test_harness::{RecordedEditors, redraw};
    use desktop_app::editors::{Editor, open_with};

    let _editors = cx.update(|cx| RecordedEditors::install(&[Editor::Cursor, Editor::Zed], cx));
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (shell, cx) = open_library(cx, &library);
    shell.update_in(cx, |shell, window, cx| {
        shell.show_settings(&crate::actions::ShowSettings, window, cx);
    });
    settle_library(cx);
    let button = |cx: &mut gpui::VisualTestContext| {
        cx.update(|window, _| {
            desktop_ui::rendered_node(window, "settings-editor")
                .label()
                .map(str::to_owned)
        })
    };
    assert_eq!(button(cx).as_deref(), Some("Open files in, Automatic"));
    click("settings-editor", cx);
    redraw(cx);
    let zed = cx.update(|window, _| {
        let nodes = gpui_base::test_support::snapshots(window);
        for name in ["Automatic", "Cursor", "Zed"] {
            assert!(
                nodes.iter().any(|node| node.label() == Some(name)),
                "the menu offers {name}"
            );
        }
        nodes
            .iter()
            .find(|node| node.label() == Some("Zed"))
            .map_or_else(|| panic!("no Zed"), |node| node.bounds().center())
    });
    cx.simulate_click(zed, gpui::Modifiers::default());
    settle_library(cx);
    assert_eq!(button(cx).as_deref(), Some("Open files in, Zed"));
    cx.update(|_, cx| {
        let label = open_with(std::path::Path::new("AGENTS.md"), cx).label();
        assert_eq!(label, "Open in Zed");
    });
}
