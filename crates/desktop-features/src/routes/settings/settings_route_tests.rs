//! Settings routes observe the single preference writer: values and failures reach every
//! open route.

use std::sync::{Arc, Mutex};

use gpui::{AppContext as _, TestAppContext};
use runtime::preferences::AgentWritePolicy;

use crate::routes::settings::settings_route::SettingsRoute;
use desktop_app::account_session::AccountRuntime;
use desktop_app::preference_writer::{
    PreferenceError, change_appearance, current_agent_writes, set_agent_writes_with,
};
use desktop_app::preferences::{AppearancePreferences, ThemePreference};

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

/// Turning "Agents can run evals" on saves the switches and budget together through the
/// background writer; a failed save keeps the desired value and reports the failure.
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
