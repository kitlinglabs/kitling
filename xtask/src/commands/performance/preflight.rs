use std::{
    fs,
    path::{Component, Path, PathBuf},
    process::{Command as ProcessCommand, Stdio},
};

use serde::{Deserialize, Serialize};

use crate::support::provenance::command_output;

pub(super) const NATIVE_TEMPLATE: &str = "Time Profiler";
const MAX_INFO_PLIST_BYTES: u64 = 1024 * 1024;
const MAX_PLIST_VALUE_BYTES: usize = 256;
const NATIVE_MILESTONE_LIMITATION: &str = "the raw trace carries no app milestones and JSON milestone extraction is unavailable; app milestones come from the JSONL ledger";
const NATIVE_TEMPLATE_LIMITATION: &str =
    "list templates is advisory; only the xctrace record attempt confirms the requested template";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent preflight facts reported as JSON"
)]
pub struct NativePreflight {
    pub app_supplied: bool,
    pub app_present: bool,
    pub app_basename: Option<String>,
    pub app_is_bundle: bool,
    pub app_signing_verified: bool,
    pub app_runnable: bool,
    pub xctrace_available: bool,
    pub xctrace_version: String,
    pub requested_template: String,
    pub template_available: bool,
    #[serde(default)]
    pub template_limitation: Option<String>,
    pub available_instruments: Vec<String>,
    pub instruments_inventory_available: bool,
    pub devices_inventory_available: bool,
    pub device_count: usize,
    pub timeout_ms: u64,
    pub timeout_policy: String,
    pub cancellation_policy: String,
    pub app_milestones_available: bool,
    pub milestone_limitation: String,
    pub record_exit_code: Option<i32>,
    pub record_timed_out: bool,
}

/// What this machine's `xctrace` prints about itself. Reading it takes seconds.
struct Xctrace {
    available: bool,
    version: Option<String>,
    templates: Option<String>,
    devices: Option<String>,
}

impl Xctrace {
    fn read() -> Self {
        Self {
            available: command_succeeded("xcrun", &["--find", "xctrace"]),
            version: command_output("xcrun", &["xctrace", "version"]),
            templates: command_output("xcrun", &["xctrace", "list", "templates"]),
            devices: command_output("xcrun", &["xctrace", "list", "devices"]),
        }
    }
}

pub(super) fn native_preflight(app: Option<&Path>, timeout_ms: u64) -> NativePreflight {
    preflight_with(app, timeout_ms, &Xctrace::read())
}

fn preflight_with(app: Option<&Path>, timeout_ms: u64, xctrace: &Xctrace) -> NativePreflight {
    let app_present = app.is_some_and(|path| path.is_file() || path.is_dir());
    let app_is_bundle = app.is_some_and(|path| path.extension().is_some_and(|ext| ext == "app"));
    let app_runnable = app.is_some_and(app_launch_target_is_runnable);
    let app_signing_verified = app_present && app.is_some_and(codesign_verified);
    let xctrace_version = xctrace
        .version
        .as_deref()
        .and_then(safe_status_line)
        .unwrap_or_else(|| "unknown".to_owned());
    let available_instruments = xctrace
        .templates
        .as_deref()
        .map_or_default(safe_inventory_labels);
    // `list templates` is advisory on current Xcode releases: Time Profiler
    // can be accepted by `record --template` even when it is omitted here.
    // The recording attempt is the authoritative availability check.
    let template_available = xctrace.available;
    let device_count = xctrace.devices.as_deref().map_or(0, inventory_count);
    NativePreflight {
        app_supplied: app.is_some(),
        app_present,
        app_basename: app.and_then(safe_basename),
        app_is_bundle,
        app_signing_verified,
        app_runnable,
        xctrace_available: xctrace.available,
        xctrace_version,
        requested_template: NATIVE_TEMPLATE.to_owned(),
        template_available,
        template_limitation: Some(NATIVE_TEMPLATE_LIMITATION.to_owned()),
        available_instruments,
        instruments_inventory_available: xctrace.templates.is_some(),
        devices_inventory_available: xctrace.devices.is_some(),
        device_count,
        timeout_ms,
        timeout_policy: "wait for after_content_frame while retaining xctrace time-limit and runner grace bounds".to_owned(),
        cancellation_policy: "runner interrupts the profiler child after timeout so the trace is finalized, then kills it after a bounded grace; signal exits are cancelled".to_owned(),
        app_milestones_available: false,
        milestone_limitation: NATIVE_MILESTONE_LIMITATION.to_owned(),
        record_exit_code: None,
        record_timed_out: false,
    }
}

fn app_launch_target_is_runnable(path: &Path) -> bool {
    resolve_app_launch_target(path).is_some()
}

pub(super) fn resolve_app_launch_target(path: &Path) -> Option<PathBuf> {
    if path.is_file() {
        return Some(path.to_path_buf());
    }
    if !path.is_dir() || path.extension().is_none_or(|extension| extension != "app") {
        return None;
    }
    let info_path = path.join("Contents").join("Info.plist");
    let executable = plist_executable_value(&info_path)?;
    let mut components = Path::new(&executable).components();
    if executable.is_empty()
        || executable.len() > MAX_PLIST_VALUE_BYTES
        || !matches!(components.next(), Some(Component::Normal(_)))
        || components.next().is_some()
    {
        return None;
    }
    let executable = path.join("Contents").join("MacOS").join(executable);
    executable.is_file().then_some(executable)
}

fn plist_executable_value(path: &Path) -> Option<String> {
    let metadata = fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_INFO_PLIST_BYTES {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    let xml_value = std::str::from_utf8(&bytes)
        .ok()
        .and_then(|document| plist_string_value(document, "CFBundleExecutable"))
        .map(ToOwned::to_owned);
    xml_value.or_else(|| plist_executable_from_plutil(path))
}

#[cfg(target_os = "macos")]
fn plist_executable_from_plutil(path: &Path) -> Option<String> {
    let output = ProcessCommand::new("/usr/bin/plutil")
        .args(["-extract", "CFBundleExecutable", "raw", "-o", "-", "--"])
        .arg(path)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() || output.stdout.len() > MAX_PLIST_VALUE_BYTES.saturating_add(2) {
        return None;
    }
    let value = String::from_utf8(output.stdout)
        .ok()?
        .trim_end_matches(['\r', '\n'])
        .to_owned();
    (!value.is_empty()).then_some(value)
}

#[cfg(not(target_os = "macos"))]
fn plist_executable_from_plutil(_path: &Path) -> Option<String> {
    None
}

fn plist_string_value<'a>(document: &'a str, key: &str) -> Option<&'a str> {
    let key_marker = format!("<key>{key}</key>");
    let key_end = document.find(&key_marker)? + key_marker.len();
    let value_start = document[key_end..].find("<string>")? + key_end + "<string>".len();
    let value_end = document[value_start..].find("</string>")? + value_start;
    Some(&document[value_start..value_end])
}

fn codesign_verified(path: &Path) -> bool {
    ProcessCommand::new("codesign")
        .args(["--verify", "--deep", "--strict"])
        .arg(path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

pub(super) fn safe_basename(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    let safe = name.len() <= 64
        && !name.is_empty()
        && name.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')
        });
    safe.then(|| name.to_owned())
}

fn safe_status_line(value: &str) -> Option<String> {
    value.lines().find_map(|line| {
        let line = line.trim();
        let safe = !line.is_empty()
            && line.len() <= 128
            && !line.contains('/')
            && !line.contains('\\')
            && line.chars().all(|character| {
                character.is_ascii_alphanumeric() || " .:_-()".contains(character)
            });
        safe.then(|| line.to_owned())
    })
}

pub(super) fn safe_inventory_labels(value: &str) -> Vec<String> {
    value
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            let safe = !line.is_empty()
                && !line.starts_with('=')
                && line.len() <= 64
                && !line.contains('/')
                && !line.contains('\\')
                && line.chars().all(|character| {
                    character.is_ascii_alphanumeric() || " .:_-()".contains(character)
                });
            safe.then(|| line.to_owned())
        })
        .take(128)
        .collect()
}

fn inventory_count(value: &str) -> usize {
    value
        .lines()
        .filter(|line| {
            let line = line.trim();
            !line.is_empty()
                && !line.starts_with('=')
                && !line.contains('/')
                && !line.contains('\\')
                && !line.starts_with("No devices available")
        })
        .count()
}

fn command_succeeded(program: &str, args: &[&str]) -> bool {
    ProcessCommand::new(program)
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

#[cfg(test)]
mod tests {
    use anyhow::Result;

    use super::*;
    use crate::commands::performance::artifact::is_safe_relative_path;

    #[test]
    fn safe_paths_and_native_metadata_never_emit_parent_paths() -> Result<()> {
        assert!(is_safe_relative_path("result/events.json"));
        assert!(!is_safe_relative_path("/tmp/fixture/events.json"));
        assert!(!is_safe_relative_path("../fixture/events.json"));
        assert_eq!(
            safe_basename(Path::new("/tmp/private/Kitling.app")),
            Some("Kitling.app".to_owned())
        );
        assert!(
            safe_inventory_labels("Allocations\n/private/user/prompt.txt\nTime Profiler")
                .iter()
                .all(|label| !label.contains('/'))
        );

        let xctrace = Xctrace {
            available: true,
            version: Some("xctrace version 26.0 (17A1)".to_owned()),
            templates: Some("Allocations\n/tmp/private/prompt.txt\nTime Profiler".to_owned()),
            devices: Some("== Devices ==\nMac (1234)".to_owned()),
        };
        let preflight =
            preflight_with(Some(Path::new("/tmp/private/Kitling.app")), 1_000, &xctrace);
        let json = serde_json::to_string(&preflight)?;
        assert!(json.contains("Kitling.app"));
        assert!(!json.contains("/tmp/private"));
        assert!(!json.contains("prompt.txt"));
        Ok(())
    }

    #[test]
    fn app_bundle_launch_target_uses_cf_bundle_executable() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let app = temporary.path().join("Kitling.app");
        let macos = app.join("Contents").join("MacOS");
        fs::create_dir_all(&macos)?;
        fs::write(
            app.join("Contents").join("Info.plist"),
            r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleExecutable</key><string>kitling-native</string>
</dict></plist>"#,
        )?;
        let executable = macos.join("kitling-native");
        fs::write(&executable, b"binary")?;
        fs::write(macos.join("unrelated-helper"), b"helper")?;

        assert_eq!(resolve_app_launch_target(&app), Some(executable));
        assert!(app_launch_target_is_runnable(&app));
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn app_bundle_binary_info_plist_uses_cf_bundle_executable() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let app = temporary.path().join("Kitling.app");
        let contents = app.join("Contents");
        let macos = contents.join("MacOS");
        fs::create_dir_all(&macos)?;
        let xml = temporary.path().join("Info.xml");
        let info = contents.join("Info.plist");
        fs::write(
            &xml,
            "<plist><dict><key>CFBundleExecutable</key><string>kitling-binary-plist</string></dict></plist>",
        )?;
        let status = ProcessCommand::new("/usr/bin/plutil")
            .args(["-convert", "binary1", "-o"])
            .arg(&info)
            .arg(&xml)
            .status()?;
        assert!(status.success());
        let executable = macos.join("kitling-binary-plist");
        fs::write(&executable, b"binary")?;

        assert_eq!(resolve_app_launch_target(&app), Some(executable));
        Ok(())
    }

    #[test]
    fn app_bundle_launch_target_rejects_missing_or_unsafe_executables() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let app = temporary.path().join("Kitling.app");
        fs::create_dir_all(app.join("Contents").join("MacOS"))?;
        let info = app.join("Contents").join("Info.plist");

        fs::write(
            &info,
            "<plist><dict><key>CFBundleExecutable</key><string>missing</string></dict></plist>",
        )?;
        assert_eq!(resolve_app_launch_target(&app), None);

        fs::write(
            info,
            "<plist><dict><key>CFBundleExecutable</key><string>../outside</string></dict></plist>",
        )?;
        assert_eq!(resolve_app_launch_target(&app), None);
        Ok(())
    }

    #[test]
    fn inventory_count_treats_an_empty_host_device_list_as_empty() {
        assert_eq!(
            inventory_count("No devices available for the recording\n"),
            0
        );
        assert_eq!(inventory_count("== Devices ==\nMy Mac\n"), 1);
    }
}
