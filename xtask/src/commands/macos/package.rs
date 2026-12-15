use std::fs;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};
use runtime::catalog::{CatalogConfig, release_problems};

use super::bundle;
use crate::support::fs::{command_available, ensure_file, remove_file};

/// Refuses a release whose Discover page would open empty. `cargo xtask macos bundle` stays
/// available for builds that are not released.
fn ensure_catalog_published(config: &CatalogConfig) -> Result<()> {
    let problems = release_problems(config);
    if problems.is_empty() {
        return Ok(());
    }
    let reasons = problems
        .iter()
        .map(|problem| format!("  - {problem}"))
        .collect::<Vec<_>>()
        .join("\n");
    bail!("the Kitling catalog is not ready to release:\n{reasons}");
}

fn disk_image_name(version: &str) -> String {
    format!("Kitling-{version}-macos.dmg")
}

pub fn run(root: &Path) -> Result<()> {
    ensure_catalog_published(&CatalogConfig::production(None))?;

    // Signing is selected in `bundle::build` (ad-hoc for development bundles unless
    // KITLING_SIGNING_IDENTITY is set; production bundles require it); notarization runs after
    // this step.
    if !command_available("ditto") || !command_available("hdiutil") {
        bail!("macOS package requires both ditto and hdiutil");
    }

    let bundle = bundle::build(root)?;
    let target_dir = bundle
        .path
        .parent()
        .context("bundle has no target directory")?;
    let disk_image = target_dir.join(disk_image_name(&bundle.version));
    remove_file(&disk_image)?;

    let staging = tempfile::Builder::new()
        .prefix("Kitling-dmg-staging-")
        .tempdir_in(target_dir)
        .context("could not create DMG staging directory")?;
    let staged_app = staging.path().join("Kitling.app");
    let status = Command::new("ditto")
        .arg(&bundle.path)
        .arg(&staged_app)
        .status()
        .context("could not run ditto")?;
    if !status.success() {
        bail!("ditto staging failed with status {status}");
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink("/Applications", staging.path().join("Applications"))
        .context("could not create Applications symlink in DMG staging directory")?;

    println!("==> disk image");
    let status = Command::new("hdiutil")
        .args(["create", "-quiet", "-volname", "Kitling", "-srcfolder"])
        .arg(staging.path())
        // LZMA (`ULMO`, macOS 10.15+; Kitling needs 13) makes the download about 30% smaller
        // than zlib (`UDZO`) for the same app.
        .args(["-ov", "-format", "ULMO"])
        .arg(&disk_image)
        .status()
        .context("could not run hdiutil")?;
    staging
        .close()
        .context("could not remove DMG staging directory")?;
    if !status.success() {
        bail!("hdiutil failed with status {status}");
    }
    ensure_file(&disk_image)?;
    if fs::metadata(&disk_image)
        .with_context(|| format!("could not inspect {}", disk_image.display()))?
        .len()
        == 0
    {
        bail!("disk image is empty: {}", disk_image.display());
    }

    if let Some(identity) = bundle.signing_identity.as_deref() {
        if !command_available("codesign") {
            bail!("Developer ID signing identity is set but codesign is unavailable");
        }
        println!("==> Developer ID codesign: disk image");
        let status = Command::new("codesign")
            .args(bundle::dmg_codesign_args(identity, &disk_image))
            .status()
            .context("could not run codesign on disk image")?;
        if !status.success() {
            bail!("codesign of disk image failed with status {status}");
        }
        let status = Command::new("codesign")
            .args(["--verify", "--verbose=2"])
            .arg(&disk_image)
            .status()
            .context("could not verify codesign signature on disk image")?;
        if !status.success() {
            bail!("codesign verification failed for {}", disk_image.display());
        }
    }

    let debug_symbols_archive =
        target_dir.join(format!("Kitling-{}-macos-dSYM.zip", bundle.version));
    remove_file(&debug_symbols_archive)?;
    if let Some(debug_symbols) = &bundle.debug_symbols {
        println!("==> debug symbols archive");
        let status = Command::new("ditto")
            .args(["-c", "-k", "--keepParent"])
            .arg(debug_symbols)
            .arg(&debug_symbols_archive)
            .status()
            .context("could not run ditto")?;
        if !status.success() {
            bail!("ditto failed with status {status}");
        }
        ensure_file(&debug_symbols_archive)?;
    }

    println!("bundle: {}", bundle.path.display());
    println!("disk image: {}", disk_image.display());
    if bundle.debug_symbols.is_some() {
        println!("debug symbols: {}", debug_symbols_archive.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use domain::catalog::CatalogKeys;
    use runtime::catalog::CatalogConfig;

    use super::{disk_image_name, ensure_catalog_published};

    #[test]
    fn disk_image_name_is_versioned_and_local_only() {
        assert_eq!(disk_image_name("0.1.0"), "Kitling-0.1.0-macos.dmg");
    }

    #[test]
    fn an_unpublished_catalog_stops_the_package_and_says_why() {
        let config = CatalogConfig {
            keys: CatalogKeys {
                primary: None,
                backup: None,
            },
            bundled: Vec::new(),
            directory: None,
            url: "https://catalog.kitling.invalid/kitling-catalog.json".to_owned(),
        };
        let message = ensure_catalog_published(&config)
            .err()
            .map_or_default(|error| error.to_string());
        assert!(message.contains("public keys"), "{message}");
        assert!(message.contains("placeholder"), "{message}");
    }
}
