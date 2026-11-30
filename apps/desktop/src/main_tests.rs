use super::*;
use desktop_app::resource_edit_session::parse_tags;
use domain::harness::HarnessId;
use std::ffi::OsString;

#[test]
fn startup_flags_accept_split_and_equals_paths_and_reject_missing_ones() {
    let args = |values: &[&str]| {
        std::iter::once("kitling")
            .chain(values.iter().copied())
            .map(OsString::from)
            .collect::<Vec<_>>()
    };
    let path = |value: &str| Ok(Some(PathBuf::from(value)));
    let missing = |flag| Err(StartupArgumentError::MissingPath(flag));
    for (values, flag, expected) in [
        (
            &["--data-dir", "/tmp/library"][..],
            "--data-dir",
            path("/tmp/library"),
        ),
        (
            &["--data-dir=/tmp/library"],
            "--data-dir",
            path("/tmp/library"),
        ),
        (&[], "--data-dir", Ok(None)),
        (&["--data-dir"], "--data-dir", missing("--data-dir")),
        (&["--data-dir="], "--data-dir", missing("--data-dir")),
        (
            &[
                "--data-dir",
                "/tmp/library",
                "--performance-output=/tmp/performance.jsonl",
            ],
            "--performance-output",
            path("/tmp/performance.jsonl"),
        ),
        (
            &["--performance-output"],
            "--performance-output",
            missing("--performance-output"),
        ),
    ] {
        assert_eq!(flag_path(args(values), flag), expected, "{values:?}");
    }
    assert_eq!(
        StartupArgumentError::MissingPath("--data-dir").to_string(),
        "--data-dir requires a path"
    );
}

#[test]
fn startup_uses_saved_library_only_when_the_argument_is_absent() {
    let saved = PathBuf::from("/tmp/saved-library");
    assert_eq!(
        data_root_or_fallback(Ok(None), Some(saved.clone())),
        Ok(Some(saved))
    );
    assert_eq!(
        data_root_or_fallback(
            flag_path(
                [OsString::from("kitling"), OsString::from("--data-dir")],
                "--data-dir",
            ),
            Some(PathBuf::from("/tmp/saved-library")),
        ),
        Err(StartupArgumentError::MissingPath("--data-dir"))
    );
}

fn embedded_svg(path: &str) -> String {
    let asset = AppAssets::get(path).unwrap_or_else(|| panic!("missing SVG asset: {path}"));
    String::from_utf8(asset.data.into_owned())
        .unwrap_or_else(|error| panic!("invalid UTF-8 in {path}: {error}"))
}

#[test]
fn every_harness_brand_asset_is_embedded_and_named() {
    for harness in HarnessId::BUILT_IN {
        let path = harness_icon_path(harness);
        let svg = embedded_svg(path);

        assert!(svg.contains("<svg"), "{path} should be an SVG");
        assert!(svg.contains("<title>"), "{path} should retain its title");
        assert!(svg.contains("viewBox="), "{path} should define a view box");
        // OpenCode's, Pi's, Copilot's, Cline's, Kiro's and Amp's marks are monochrome and follow
        // the text color.
        if !matches!(
            harness,
            HarnessId::OpenCode
                | HarnessId::Pi
                | HarnessId::Copilot
                | HarnessId::Cline
                | HarnessId::Kiro
                | HarnessId::Amp
        ) {
            assert!(
                !svg.contains("currentColor"),
                "{path} must retain its brand colors when rendered as an image"
            );
        }
        assert!(
            svg.contains("fill=") || svg.contains("stroke="),
            "{path} should define visible vector paint"
        );
    }
}

#[test]
fn the_custom_harness_fallback_icon_is_embedded_and_monochrome() {
    let svg = embedded_svg(desktop_features::features::harness_icons::CUSTOM_ICON_PATH);
    assert!(svg.contains("<svg") && svg.contains("currentColor"));
}

#[test]
fn supplied_brand_assets_keep_their_artwork() {
    for (harness, present, absent) in [
        (
            HarnessId::DeepSeek,
            &["fill=\"#4D6BFE\""][..],
            &["currentColor"][..],
        ),
        (
            HarnessId::Codex,
            &["<title>OpenAI</title>", "M9.205 8.658"],
            &["M9.064 3.344"],
        ),
        (
            HarnessId::OpenCode,
            &["<title>opencode</title>", "M16 6H8v12h8V6", "currentColor"],
            &[],
        ),
    ] {
        let svg = embedded_svg(harness_icon_path(harness));
        for text in present {
            assert!(svg.contains(text), "{harness:?} should contain {text}");
        }
        for text in absent {
            assert!(!svg.contains(text), "{harness:?} should not contain {text}");
        }
    }
}

#[test]
fn manual_refresh_is_only_contextual_for_a_watch_error() {
    assert!(library_watch_needs_retry(&LibraryWatchStatus::Error(
        desktop_app::library_session::LibraryWatchStatusError::RegistrationFailed
    )));
    assert!(!library_watch_needs_retry(&LibraryWatchStatus::Starting));
    assert!(!library_watch_needs_retry(
        &LibraryWatchStatus::WaitingForLibrary
    ));
    assert!(!library_watch_needs_retry(&LibraryWatchStatus::Watching));
    assert!(!library_watch_needs_retry(&LibraryWatchStatus::Pending));
}

#[test]
fn local_library_errors_are_deduplicated_and_page_failures_take_priority() {
    assert_eq!(
        library_data_error_kind(
            false,
            &desktop_app::library_session::LibraryOpen::default(),
            true,
            &LibraryWatchStatus::Error(
                desktop_app::library_session::LibraryWatchStatusError::RegistrationFailed
            ),
        ),
        Some(LibraryDataErrorKind::Refresh),
    );
    assert_eq!(
        library_data_error_kind(
            true,
            &desktop_app::library_session::LibraryOpen::default(),
            true,
            &LibraryWatchStatus::Error(
                desktop_app::library_session::LibraryWatchStatusError::RegistrationFailed
            ),
        ),
        Some(LibraryDataErrorKind::Items),
    );
}

#[test]
fn scan_timestamps_are_readable_without_changing_the_scan_identity() {
    assert_eq!(
        display_scan_timestamp("2026-08-11T13:58:00.000+00:00"),
        "2026-08-11 13:58:00.000 UTC"
    );
    assert_eq!(
        source_scan_last_checked_label("2026-08-11T13:58:00.000+00:00"),
        "Last checked 2026-08-11 13:58:00.000 UTC"
    );
}

#[test]
fn tags_are_trimmed_and_empty_values_are_removed() {
    assert_eq!(
        parse_tags(" review, adopted, , Security "),
        vec!["review", "adopted", "Security"]
    );
}

/// Opening the app shows a window; only a login launch with Setup done stays in the menu bar.
#[cfg(target_os = "macos")]
#[test]
fn startup_window_opens_except_for_a_settled_login_launch() {
    let user_launch = StartupWindow {
        launch: Launch::ByPerson,
        menu_bar_ready: true,
        setup_pending: false,
        diagnostics: false,
    };
    let login = StartupWindow {
        launch: Launch::AtLogin,
        ..user_launch
    };
    assert!(opens_window_at_startup(user_launch));
    assert!(!opens_window_at_startup(login));
    assert!(opens_window_at_startup(StartupWindow {
        setup_pending: true,
        ..login
    }));
    assert!(opens_window_at_startup(StartupWindow {
        menu_bar_ready: false,
        ..login
    }));
    assert!(opens_window_at_startup(StartupWindow {
        diagnostics: true,
        ..login
    }));
}
