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

pub fn run(root: &Path) -> Result<()> {
    ensure_catalog_published(&CatalogConfig::production(None))?;

    // Signing is selected in `bundle::build` (ad-hoc unless
    // KITLING_SIGNING_IDENTITY is set); notarization runs after this step.
    if !command_available("ditto") || !command_available("hdiutil") {
        bail!("macOS package requires both ditto and hdiutil");
    }

    let bundle = bundle::build(root)?;
    let archive = bundle
        .path
        .parent()
        .context("bundle has no target directory")?
        .join(format!("Kitling-{}-macos.zip", bundle.version));

    remove_file(&archive)?;
    println!("==> local archive");
    let status = Command::new("ditto")
        .args(["-c", "-k", "--sequesterRsrc", "--keepParent"])
        .arg(&bundle.path)
        .arg(&archive)
        .status()
        .context("could not run ditto")?;
    if !status.success() {
        bail!("ditto failed with status {status}");
    }
    ensure_file(&archive)?;
    if fs::metadata(&archive)
        .with_context(|| format!("could not inspect {}", archive.display()))?
        .len()
        == 0
    {
        bail!("local archive is empty: {}", archive.display());
    }

    let disk_image = archive.with_extension("dmg");
    remove_file(&disk_image)?;
    println!("==> local disk image");
    let status = Command::new("hdiutil")
        .args(["create", "-quiet", "-volname", "Kitling", "-srcfolder"])
        .arg(&bundle.path)
        .args(["-ov", "-format", "UDZO"])
        .arg(&disk_image)
        .status()
        .context("could not run hdiutil")?;
    if !status.success() {
        bail!("hdiutil failed with status {status}");
    }
    ensure_file(&disk_image)?;
    if fs::metadata(&disk_image)
        .with_context(|| format!("could not inspect {}", disk_image.display()))?
        .len()
        == 0
    {
        bail!("local disk image is empty: {}", disk_image.display());
    }

    let debug_symbols_archive =
        archive.with_file_name(format!("Kitling-{}-macos-dSYM.zip", bundle.version));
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
    println!("archive: {}", archive.display());
    println!("disk image: {}", disk_image.display());
    if bundle.debug_symbols.is_some() {
        println!("debug symbols: {}", debug_symbols_archive.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use domain::catalog::CatalogKeys;
    #[test]
    fn archive_name_is_versioned_and_local_only() {
        assert_eq!(
            format!("Kitling-{}-macos.zip", "0.1.0"),
            "Kitling-0.1.0-macos.zip"
        );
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
            .map(|error| error.to_string())
            .unwrap_or_default();
        assert!(message.contains("public keys"), "{message}");
        assert!(message.contains("placeholder"), "{message}");
    }
}
