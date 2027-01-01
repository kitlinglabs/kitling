use super::*;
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
    for (values, expected_data_dir, expected_perf, expected_launch) in [
        (
            &["--data-dir", "/tmp/library"][..],
            path("/tmp/library"),
            Ok(None),
            Launch::ByPerson,
        ),
        (
            &["--data-dir=/tmp/library"],
            path("/tmp/library"),
            Ok(None),
            Launch::ByPerson,
        ),
        (&[], Ok(None), Ok(None), Launch::ByPerson),
        (
            &["--data-dir"],
            missing("--data-dir"),
            Ok(None),
            Launch::ByPerson,
        ),
        (
            &["--data-dir="],
            missing("--data-dir"),
            Ok(None),
            Launch::ByPerson,
        ),
        (
            &[
                "--data-dir",
                "/tmp/library",
                "--performance-output=/tmp/performance.jsonl",
                infrastructure::setup_preference::LAUNCHED_AT_LOGIN_ARG,
            ],
            path("/tmp/library"),
            path("/tmp/performance.jsonl"),
            Launch::AtLogin,
        ),
        (
            &["--performance-output"],
            Ok(None),
            missing("--performance-output"),
            Launch::ByPerson,
        ),
    ] {
        let parsed = StartupArgs::parse(args(values));
        assert_eq!(parsed.data_dir, expected_data_dir, "{values:?}");
        assert_eq!(parsed.performance_output, expected_perf, "{values:?}");
        assert_eq!(parsed.launch, expected_launch, "{values:?}");
    }
    assert_eq!(
        StartupArgumentError::MissingPath("--data-dir").to_string(),
        "--data-dir requires a path"
    );
}

#[test]
fn an_unknown_argument_prints_the_usage_instead_of_opening_the_library() {
    let answer = |values: &[&str]| {
        let args = std::iter::once("kitling").chain(values.iter().copied());
        refusal(
            &StartupArgs::parse(args.map(OsString::from)),
            None,
            Some(OsStr::new("/tmp/harness-home")),
        )
    };
    assert_eq!(answer(&["--help"]), Some((0, USAGE.to_owned())));
    assert_eq!(answer(&["-h"]), Some((0, USAGE.to_owned())));
    for unknown in ["--datadir", "--data-dirs=/tmp", "help"] {
        let (code, message) = answer(&["--data-dir", "/tmp/library", unknown])
            .unwrap_or_else(|| panic!("{unknown} is refused"));
        assert_eq!(code, 2, "{unknown}");
        assert!(
            message.starts_with(&format!("kitling-desktop: unexpected argument {unknown}\n")),
            "{message}"
        );
    }
    for accepted in [
        &[][..],
        &["--data-dir", "/tmp/library", "--performance-output=/tmp/p"],
        &[infrastructure::setup_preference::LAUNCHED_AT_LOGIN_ARG],
        &["-psn_0_1234"],
        &[
            "-ApplePersistenceIgnoreState",
            "YES",
            "--data-dir=/tmp/library",
        ],
    ] {
        assert_eq!(answer(accepted), None, "{accepted:?}");
    }
}

#[test]
fn another_library_is_refused_while_it_would_reach_the_persons_own_harnesses() {
    let own = Path::new("/Users/someone/Library/Application Support/Kitling/Library");
    let answer = |data_dir: &str, harness_home: Option<&str>| {
        let args = ["kitling", "--data-dir", data_dir].map(OsString::from);
        refusal(
            &StartupArgs::parse(args),
            Some(own),
            harness_home.map(OsStr::new),
        )
    };
    for harness_home in [None, Some("")] {
        let (code, message) =
            answer("/tmp/library", harness_home).unwrap_or_else(|| panic!("it is refused"));
        assert_eq!(code, 2);
        assert!(
            message.contains("KITLING_HARNESS_HOME=/tmp/kitling-harness-home"),
            "{message}"
        );
    }
    assert_eq!(answer("/tmp/library", Some("/tmp/home")), None);
    assert_eq!(answer(&own.to_string_lossy(), None), None);
    let no_arguments = StartupArgs::parse([OsString::from("kitling")]);
    assert_eq!(refusal(&no_arguments, Some(own), None), None);
}

#[test]
fn startup_uses_saved_library_only_when_the_argument_is_absent() {
    let saved = PathBuf::from("/tmp/saved-library");
    assert_eq!(
        data_root_or_fallback(Ok(None), Some(saved.clone())),
        Ok(Some(saved))
    );
    let parsed = StartupArgs::parse([OsString::from("kitling"), OsString::from("--data-dir")]);
    assert_eq!(
        data_root_or_fallback(parsed.data_dir, Some(PathBuf::from("/tmp/saved-library"))),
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
        // OpenCode's, Pi's, omp's, Copilot's, Cline's, Kiro's and Amp's marks are monochrome and
        // follow the text color.
        if !matches!(
            harness,
            HarnessId::OpenCode
                | HarnessId::Pi
                | HarnessId::Omp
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
