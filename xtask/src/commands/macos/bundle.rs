use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::support::fs::{
    command_available, copy_file, copy_tree, ensure_dir, ensure_file, remove_directory,
};

const APP_NAME: &str = "Kitling";
/// The executable inside `Kitling.app`, named by `CFBundleExecutable`.
const BINARY_NAME: &str = "Kitling";
/// The desktop package's Cargo binary. It differs from the CLI's `kitling` binary by more than
/// case, so both coexist in one target directory on case-insensitive file systems.
const CARGO_BINARY_NAME: &str = "kitling-desktop";
/// The CLI package and binary, bundled as a helper tool so Settings can link it onto the PATH.
/// It lives in `Contents/Helpers`, not beside `Kitling` in `Contents/MacOS`, where the two names
/// would collide on case-insensitive file systems.
const CLI_PACKAGE: &str = "kitling-cli";
const CLI_BINARY_NAME: &str = "kitling";
// Release packaging selects the production identity with
// `KITLING_BUNDLE_IDENTITY=production`; local builds default to development.
const PRODUCTION_IDENTIFIER: &str = "ai.kitling.desktop";
const DEVELOPMENT_IDENTIFIER: &str = "ai.kitling.desktop.dev";
const BUNDLE_IDENTITY_ENV: &str = "KITLING_BUNDLE_IDENTITY";
const SIGNING_IDENTITY_ENV: &str = "KITLING_SIGNING_IDENTITY";
const ENTITLEMENTS_PATH: &str = "apps/desktop/macos/Kitling.entitlements";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BundleIdentity {
    Development,
    Production,
}

impl BundleIdentity {
    const fn identifier(self) -> &'static str {
        match self {
            Self::Development => DEVELOPMENT_IDENTIFIER,
            Self::Production => PRODUCTION_IDENTIFIER,
        }
    }

    fn from_environment() -> Result<Self> {
        match env::var(BUNDLE_IDENTITY_ENV) {
            Ok(value) => Self::parse(&value),
            Err(env::VarError::NotPresent) => Ok(Self::Development),
            Err(error) => Err(anyhow::Error::new(error)),
        }
    }

    fn parse(value: &str) -> Result<Self> {
        match value {
            "" | "development" => Ok(Self::Development),
            "production" => Ok(Self::Production),
            other => {
                bail!("{BUNDLE_IDENTITY_ENV} must be development or production, got `{other}`")
            }
        }
    }
}

/// How the assembled bundle is signed. Developer ID signing is selected by
/// setting `KITLING_SIGNING_IDENTITY` to a keychain identity such as
/// `Developer ID Application: Name (TEAMID)`; otherwise the bundle is
/// ad-hoc signed for local use.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Signing {
    AdHoc,
    DeveloperId(String),
}

impl Signing {
    fn from_environment() -> Self {
        Self::from_identity(env::var(SIGNING_IDENTITY_ENV).ok())
    }

    fn from_identity(identity: Option<String>) -> Self {
        match identity {
            Some(identity) if !identity.trim().is_empty() => Self::DeveloperId(identity),
            _ => Self::AdHoc,
        }
    }

    const fn label(&self) -> &'static str {
        match self {
            Self::AdHoc => "ad-hoc codesign",
            Self::DeveloperId(_) => "Developer ID codesign",
        }
    }

    fn codesign_args(&self, entitlements: &Path, app: &Path) -> Vec<OsString> {
        let mut args: Vec<OsString> = vec!["--force".into()];
        match self {
            Self::AdHoc => args.extend(["--sign".into(), "-".into()]),
            Self::DeveloperId(identity) => args.extend([
                "--options".into(),
                "runtime".into(),
                "--timestamp".into(),
                "--entitlements".into(),
                entitlements.into(),
                "--sign".into(),
                identity.into(),
            ]),
        }
        args.push(app.into());
        args
    }

    /// Signs a bundled helper tool: the app's signing, without the app's entitlements, which
    /// the command does not need.
    fn helper_codesign_args(&self, helper: &Path) -> Vec<OsString> {
        let mut args: Vec<OsString> = vec!["--force".into()];
        match self {
            Self::AdHoc => args.extend(["--sign".into(), "-".into()]),
            Self::DeveloperId(identity) => args.extend([
                "--options".into(),
                "runtime".into(),
                "--timestamp".into(),
                "--sign".into(),
                identity.into(),
            ]),
        }
        args.push(helper.into());
        args
    }
}

#[derive(Debug, Clone)]
pub struct VerifiedBundle {
    pub path: PathBuf,
    pub version: String,
    /// The `.dSYM` produced by `split-debuginfo = "packed"`, when present.
    pub debug_symbols: Option<PathBuf>,
}

#[derive(Debug, Deserialize)]
struct CargoMetadata {
    packages: Vec<CargoPackage>,
    target_directory: PathBuf,
}

#[derive(Debug, Deserialize)]
struct CargoPackage {
    name: String,
    version: String,
}

#[derive(Debug, Clone)]
struct BundlePaths {
    app: PathBuf,
    contents: PathBuf,
    macos: PathBuf,
    resources: PathBuf,
    binary: PathBuf,
    helpers: PathBuf,
    cli: PathBuf,
    info_plist: PathBuf,
    icon: PathBuf,
    debug_symbols: PathBuf,
}

impl BundlePaths {
    fn new(metadata: &CargoMetadata) -> Self {
        let app = metadata.target_directory.join(format!("{APP_NAME}.app"));
        let contents = app.join("Contents");
        let macos = contents.join("MacOS");
        let resources = contents.join("Resources");
        let helpers = contents.join("Helpers");
        Self {
            app,
            contents: contents.clone(),
            macos: macos.clone(),
            resources: resources.clone(),
            binary: macos.join(BINARY_NAME),
            cli: helpers.join(CLI_BINARY_NAME),
            helpers,
            info_plist: contents.join("Info.plist"),
            icon: resources.join("icon.icns"),
            debug_symbols: metadata
                .target_directory
                .join(format!("{APP_NAME}.app.dSYM")),
        }
    }
}

pub fn run(root: &Path) -> Result<()> {
    let bundle = build(root)?;
    println!("{}", bundle.path.display());
    Ok(())
}

pub fn verify(root: &Path) -> Result<()> {
    let bundle = verify_existing(root)?;
    println!("{}", bundle.path.display());
    Ok(())
}

pub fn build(root: &Path) -> Result<VerifiedBundle> {
    let metadata = cargo_metadata(root)?;
    let paths = BundlePaths::new(&metadata);
    let profile = BuildProfile::from_environment()?;
    let identity = BundleIdentity::from_environment()?;
    let signing = Signing::from_environment();
    let binary = metadata
        .target_directory
        .join(profile.directory())
        .join(CARGO_BINARY_NAME);
    let cli_binary = metadata
        .target_directory
        .join(profile.directory())
        .join(CLI_BINARY_NAME);
    let info_source = root.join("apps/desktop/macos/Info.plist");
    let icon_source = root.join("apps/desktop/macos/icon.icns");
    let resources_source = root.join("apps/desktop/macos/resources");

    ensure_file(&info_source)?;
    ensure_file(&icon_source)?;

    println!("==> build kitling ({})", profile.label());
    let mut build_args = vec![
        "build",
        "--locked",
        "-p",
        "kitling",
        "--bin",
        CARGO_BINARY_NAME,
    ];
    if profile.is_release() {
        // Release bundles precompile the Metal shaders instead of compiling them at launch.
        build_args.extend(["--release", "--no-default-features"]);
    }
    run_command(root, "cargo", &build_args)?;
    ensure_file(&binary).with_context(|| {
        format!(
            "optimized GPUI binary was not produced at {}",
            binary.display()
        )
    })?;

    println!("==> build kitling command ({})", profile.label());
    let mut cli_build_args = vec![
        "build",
        "--locked",
        "-p",
        CLI_PACKAGE,
        "--bin",
        CLI_BINARY_NAME,
    ];
    if profile.is_release() {
        cli_build_args.push("--release");
    }
    run_command(root, "cargo", &cli_build_args)?;
    ensure_file(&cli_binary).with_context(|| {
        format!(
            "kitling command was not produced at {}",
            cli_binary.display()
        )
    })?;

    println!("==> assemble {APP_NAME}.app");
    remove_directory(&paths.app)?;
    fs::create_dir_all(&paths.macos)
        .with_context(|| format!("could not create {}", paths.macos.display()))?;
    fs::create_dir_all(&paths.resources)
        .with_context(|| format!("could not create {}", paths.resources.display()))?;
    fs::create_dir_all(&paths.helpers)
        .with_context(|| format!("could not create {}", paths.helpers.display()))?;
    copy_file(&binary, &paths.binary)?;
    copy_file(&cli_binary, &paths.cli)?;
    copy_file(&info_source, &paths.info_plist)?;
    copy_file(&icon_source, &paths.icon)?;
    if fs::symlink_metadata(&resources_source).is_ok() {
        copy_tree(&resources_source, &paths.resources)?;
    }

    remove_directory(&paths.debug_symbols)?;
    // Cargo uplifts `split-debuginfo = "packed"` output as a symlink to the
    // hashed `.dSYM` in `deps/`; copy the resolved bundle beside the app.
    if let Ok(debug_symbols_source) = fs::canonicalize(binary.with_extension("dSYM"))
        && debug_symbols_source.is_dir()
    {
        copy_tree(&debug_symbols_source, &paths.debug_symbols)?;
    }

    stamp_info_plist(&paths.info_plist, identity, &cargo_version(&metadata)?)?;
    sign_bundle_if_available(root, &paths, &signing)?;

    verify_paths(root, &metadata, &paths)
}

pub fn verify_existing(root: &Path) -> Result<VerifiedBundle> {
    let metadata = cargo_metadata(root)?;
    let paths = BundlePaths::new(&metadata);
    verify_paths(root, &metadata, &paths)
}

fn verify_paths(
    _root: &Path,
    metadata: &CargoMetadata,
    paths: &BundlePaths,
) -> Result<VerifiedBundle> {
    ensure_dir(&paths.app)?;
    ensure_dir(&paths.contents)?;
    ensure_dir(&paths.macos)?;
    ensure_dir(&paths.resources)?;
    ensure_file(&paths.binary)?;
    ensure_file(&paths.cli)?;
    ensure_file(&paths.info_plist)?;
    ensure_file(&paths.icon)?;

    let info = fs::read_to_string(&paths.info_plist)
        .with_context(|| format!("could not read {}", paths.info_plist.display()))?;
    let package = metadata
        .packages
        .iter()
        .find(|package| package.name == "kitling")
        .context("cargo metadata did not contain the kitling package")?;
    let version = package.version.clone();
    let identifier = plist_string(&info, "CFBundleIdentifier")?;
    if identifier != BundleIdentity::Development.identifier()
        && identifier != BundleIdentity::Production.identifier()
    {
        bail!(
            "unsupported bundle identifier `{identifier}` in {}",
            paths.info_plist.display()
        );
    }
    if plist_string(&info, "CFBundleExecutable")? != BINARY_NAME {
        bail!("CFBundleExecutable does not name {BINARY_NAME}");
    }
    if plist_string(&info, "CFBundlePackageType")? != "APPL" {
        bail!("CFBundlePackageType is not APPL");
    }
    ensure_url_scheme(&info)?;
    if plist_string(&info, "CFBundleShortVersionString")? != version {
        bail!(
            "bundle version does not match Cargo: expected {version} in {}",
            paths.info_plist.display()
        );
    }
    let expected_build_version = cf_bundle_build_version(&version);
    if plist_string(&info, "CFBundleVersion")? != expected_build_version {
        bail!(
            "CFBundleVersion does not match Cargo: expected {expected_build_version} in {}",
            paths.info_plist.display()
        );
    }
    if fs::metadata(&paths.binary)
        .with_context(|| format!("could not inspect {}", paths.binary.display()))?
        .len()
        == 0
    {
        bail!("bundle binary is empty: {}", paths.binary.display());
    }
    ensure_executable(&paths.binary)?;
    ensure_executable(&paths.cli)?;
    verify_code_signature_if_present(&paths.app)?;

    let debug_symbols = fs::symlink_metadata(&paths.debug_symbols)
        .is_ok_and(|metadata| metadata.is_dir())
        .then(|| paths.debug_symbols.clone());

    Ok(VerifiedBundle {
        path: paths.app.clone(),
        version,
        debug_symbols,
    })
}

fn cargo_metadata(root: &Path) -> Result<CargoMetadata> {
    let output = Command::new("cargo")
        .current_dir(root)
        .args(["metadata", "--locked", "--format-version", "1", "--no-deps"])
        .output()
        .context("could not run cargo metadata")?;
    if !output.status.success() {
        bail!(
            "cargo metadata failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    serde_json::from_slice(&output.stdout).context("could not parse cargo metadata")
}

fn cargo_version(metadata: &CargoMetadata) -> Result<String> {
    metadata
        .packages
        .iter()
        .find(|package| package.name == "kitling")
        .map(|package| package.version.clone())
        .context("cargo metadata did not contain the kitling package")
}

fn run_command(root: &Path, program: &str, args: &[&str]) -> Result<()> {
    let status = Command::new(program)
        .current_dir(root)
        .args(args)
        .status()
        .with_context(|| format!("could not run {program}"))?;
    if !status.success() {
        bail!("{program} failed with status {status}");
    }
    Ok(())
}

fn sign_bundle_if_available(root: &Path, paths: &BundlePaths, signing: &Signing) -> Result<()> {
    // Notarization (`xcrun notarytool submit` + `xcrun stapler staple`) runs
    // after packaging and needs Apple credentials; see README "Release signing".
    let label = signing.label();
    if env::var("KITLING_SKIP_CODESIGN").as_deref() == Ok("1") {
        println!("==> {label}: skipped (KITLING_SKIP_CODESIGN=1)");
        return Ok(());
    }
    if !command_available("codesign") {
        if matches!(signing, Signing::DeveloperId(_)) {
            bail!("{SIGNING_IDENTITY_ENV} is set but codesign is unavailable");
        }
        println!("==> {label}: skipped (codesign is unavailable)");
        return Ok(());
    }

    let entitlements = root.join(ENTITLEMENTS_PATH);
    if matches!(signing, Signing::DeveloperId(_)) {
        ensure_file(&entitlements)?;
    }

    // Nested code is signed before the bundle that seals it.
    println!("==> {label}: kitling command");
    let status = Command::new("codesign")
        .args(signing.helper_codesign_args(&paths.cli))
        .status()
        .context("could not run codesign")?;
    if !status.success() {
        bail!("{label} of the kitling command failed with status {status}");
    }

    println!("==> {label}");
    let status = Command::new("codesign")
        .args(signing.codesign_args(&entitlements, &paths.app))
        .status()
        .context("could not run codesign")?;
    if !status.success() {
        bail!("{label} failed with status {status}");
    }
    Ok(())
}

fn verify_code_signature_if_present(app: &Path) -> Result<()> {
    let signature = app.join("Contents/_CodeSignature");
    if fs::symlink_metadata(&signature).is_err() {
        return Ok(());
    }
    ensure_dir(&signature)?;
    if !command_available("codesign") {
        println!("warning: bundle signature present but codesign is unavailable");
        return Ok(());
    }
    let status = Command::new("codesign")
        .args(["--verify", "--deep", "--strict"])
        .arg(app)
        .status()
        .context("could not verify codesign signature")?;
    if !status.success() {
        bail!("codesign verification failed for {}", app.display());
    }
    Ok(())
}

fn stamp_info_plist(path: &Path, identity: BundleIdentity, version: &str) -> Result<()> {
    let source =
        fs::read_to_string(path).with_context(|| format!("could not read {}", path.display()))?;
    let source = replace_plist_string(&source, "CFBundleIdentifier", identity.identifier())?;
    let source = replace_plist_string(&source, "CFBundleShortVersionString", version)?;
    let source = replace_plist_string(
        &source,
        "CFBundleVersion",
        &cf_bundle_build_version(version),
    )?;
    fs::write(path, source).with_context(|| format!("could not write {}", path.display()))?;
    Ok(())
}

fn replace_plist_string(document: &str, key: &str, value: &str) -> Result<String> {
    let (start, end) = plist_string_range(document, key)?;
    let mut result = String::with_capacity(document.len() + value.len());
    result.push_str(&document[..start]);
    result.push_str(value);
    result.push_str(&document[end..]);
    Ok(result)
}

fn plist_string(document: &str, key: &str) -> Result<String> {
    let (start, end) = plist_string_range(document, key)?;
    Ok(document[start..end].to_owned())
}

fn plist_string_range(document: &str, key: &str) -> Result<(usize, usize)> {
    let key_marker = format!("<key>{key}</key>");
    let key_end = document
        .find(&key_marker)
        .map(|position| position + key_marker.len())
        .with_context(|| format!("Info.plist is missing {key}"))?;
    let value_start = document[key_end..]
        .find("<string>")
        .map(|position| key_end + position + "<string>".len())
        .with_context(|| format!("Info.plist value for {key} is not a string"))?;
    let value_end = document[value_start..]
        .find("</string>")
        .map(|position| value_start + position)
        .with_context(|| format!("Info.plist value for {key} is unterminated"))?;
    Ok((value_start, value_end))
}

/// The URL schemes the Info.plist registers (`CFBundleURLTypes` → `CFBundleURLSchemes`).
fn plist_url_schemes(document: &str) -> Result<Vec<String>> {
    let key_marker = "<key>CFBundleURLSchemes</key>";
    let Some(key_end) = document
        .find(key_marker)
        .map(|position| position + key_marker.len())
    else {
        return Ok(Vec::new());
    };
    let array = document[key_end..]
        .trim_start()
        .strip_prefix("<array>")
        .context("Info.plist value for CFBundleURLSchemes is not an array")?;
    let array = &array[..array
        .find("</array>")
        .context("Info.plist value for CFBundleURLSchemes is unterminated")?];
    Ok(array
        .split("<string>")
        .skip(1)
        .filter_map(|item| item.split_once("</string>"))
        .map(|(scheme, _)| scheme.trim().to_owned())
        .collect())
}

/// Fails unless the Info.plist registers the scheme approval links use.
fn ensure_url_scheme(document: &str) -> Result<()> {
    let scheme = domain::approval_link::SCHEME;
    if !plist_url_schemes(document)?
        .iter()
        .any(|registered| registered == scheme)
    {
        bail!("Info.plist does not register the {scheme}:// URL scheme (CFBundleURLTypes)");
    }
    Ok(())
}

fn cf_bundle_build_version(version: &str) -> String {
    version
        .split(['-', '+'])
        .next()
        .map_or_else(|| "0.0.0".to_owned(), str::to_owned)
}

fn ensure_executable(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let mode = fs::metadata(path)
            .with_context(|| format!("could not inspect {}", path.display()))?
            .permissions()
            .mode();
        if mode & 0o111 == 0 {
            bail!("bundle binary is not executable: {}", path.display());
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BuildProfile {
    Debug,
    Release,
}

impl BuildProfile {
    fn from_environment() -> Result<Self> {
        let profile = match env::var("KITLING_PROFILE") {
            Ok(profile) => profile,
            Err(env::VarError::NotPresent) => "release".to_owned(),
            Err(error) => return Err(anyhow::Error::new(error)),
        };
        match profile.as_str() {
            "debug" => Ok(Self::Debug),
            "release" => Ok(Self::Release),
            other => bail!("KITLING_PROFILE must be debug or release, got `{other}`"),
        }
    }

    const fn directory(self) -> &'static str {
        match self {
            Self::Debug => "debug",
            Self::Release => "release",
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Debug => "debug",
            Self::Release => "optimized release",
        }
    }

    const fn is_release(self) -> bool {
        matches!(self, Self::Release)
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::path::Path;

    use super::{
        BundleIdentity, Signing, cf_bundle_build_version, ensure_url_scheme, plist_url_schemes,
        replace_plist_string,
    };

    #[test]
    fn bundle_identity_defaults_to_development() -> anyhow::Result<()> {
        assert_eq!(BundleIdentity::parse("")?, BundleIdentity::Development);
        assert_eq!(
            BundleIdentity::parse("development")?,
            BundleIdentity::Development
        );
        assert_eq!(
            BundleIdentity::parse("production")?,
            BundleIdentity::Production
        );
        assert!(BundleIdentity::parse("staging").is_err());
        Ok(())
    }

    #[test]
    fn signing_falls_back_to_ad_hoc_without_an_identity() {
        assert_eq!(Signing::from_identity(None), Signing::AdHoc);
        assert_eq!(
            Signing::from_identity(Some("  ".to_owned())),
            Signing::AdHoc
        );
        let args = Signing::AdHoc.codesign_args(Path::new("e.plist"), Path::new("K.app"));
        assert_eq!(
            args,
            ["--force", "--sign", "-", "K.app"]
                .map(OsString::from)
                .to_vec()
        );
    }

    #[test]
    fn developer_id_signing_uses_hardened_runtime_and_entitlements() {
        let signing = Signing::from_identity(Some("Developer ID Application: K (T)".to_owned()));
        let args = signing.codesign_args(Path::new("e.plist"), Path::new("K.app"));
        assert_eq!(
            args,
            [
                "--force",
                "--options",
                "runtime",
                "--timestamp",
                "--entitlements",
                "e.plist",
                "--sign",
                "Developer ID Application: K (T)",
                "K.app",
            ]
            .map(OsString::from)
            .to_vec()
        );
    }

    #[test]
    fn the_helper_is_signed_like_the_app_without_its_entitlements() {
        let signing = Signing::from_identity(Some("Developer ID Application: K (T)".to_owned()));
        let args = signing.helper_codesign_args(Path::new("K.app/Contents/Helpers/kitling"));
        assert_eq!(
            args,
            [
                "--force",
                "--options",
                "runtime",
                "--timestamp",
                "--sign",
                "Developer ID Application: K (T)",
                "K.app/Contents/Helpers/kitling",
            ]
            .map(OsString::from)
            .to_vec()
        );
        assert_eq!(
            Signing::AdHoc.helper_codesign_args(Path::new("kitling")),
            ["--force", "--sign", "-", "kitling"]
                .map(OsString::from)
                .to_vec()
        );
    }

    #[test]
    fn local_identity_is_distinct_from_production_identity() {
        assert_ne!(
            BundleIdentity::Development.identifier(),
            BundleIdentity::Production.identifier()
        );
        assert_eq!(
            BundleIdentity::Development.identifier().rsplit('.').next(),
            Some("dev")
        );
    }

    #[test]
    fn build_version_drops_prerelease_and_build_metadata() {
        assert_eq!(cf_bundle_build_version("1.2.3"), "1.2.3");
        assert_eq!(cf_bundle_build_version("1.2.3-beta+build"), "1.2.3");
    }

    /// The app opens approval links (`kitling://approval/<id>`), so the bundle registers the
    /// `kitling` scheme with Launch Services, and a bundle without it fails verification.
    #[test]
    fn the_bundle_registers_the_kitling_url_scheme() -> anyhow::Result<()> {
        let source = include_str!("../../../../apps/desktop/macos/Info.plist");
        assert_eq!(plist_url_schemes(source)?, ["kitling"]);
        assert!(source.contains("<key>CFBundleURLName</key>"));
        ensure_url_scheme(source)?;

        let without = "<key>CFBundleIdentifier</key>\n<string>ai.kitling.desktop</string>";
        assert!(ensure_url_scheme(without).is_err());
        let other = "<key>CFBundleURLSchemes</key>\n<array>\n<string>other</string>\n</array>";
        assert_eq!(plist_url_schemes(other)?, ["other"]);
        assert!(ensure_url_scheme(other).is_err());
        Ok(())
    }

    #[test]
    fn plist_replacement_is_scoped_to_the_requested_key() -> anyhow::Result<()> {
        let plist = "<key>CFBundleIdentifier</key>\n<string>old.id</string>";
        assert_eq!(
            replace_plist_string(plist, "CFBundleIdentifier", "new.id")?,
            "<key>CFBundleIdentifier</key>\n<string>new.id</string>"
        );
        Ok(())
    }
}
