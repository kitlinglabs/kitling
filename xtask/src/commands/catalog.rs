//! Signing the Kitling catalog by hand.
//!
//! The catalog's Ed25519 private keys (a primary and an offline backup) stay on hardware or
//! offline: never in CI, an environment variable, or this repository. `sign` reads the key from
//! a path the maintainer names and refuses a path inside the repository.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::Subcommand;
use domain::catalog::{public_key_of, sign_catalog};
use domain::digest::{decode_hex, encode_hex};

use domain::upstream::{UpstreamPath, upstream_digest};
use harnesses::upstream_archive::read_tarball;

use super::{EXIT_USAGE, failure};
use crate::support::fs::repo_root;

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum Command {
    /// Sign catalog JSON and write the signed envelope (for example
    /// crates/runtime/catalog/kitling-catalog.json, which every release bundles).
    Sign {
        /// The private key: a file holding the 32-byte Ed25519 seed, raw or as 64 hex
        /// characters. It must live outside this repository.
        #[arg(long)]
        key: PathBuf,
        /// The catalog JSON to sign.
        #[arg(long)]
        payload: PathBuf,
        /// Where to write the signed catalog.
        #[arg(long)]
        output: PathBuf,
    },
    /// Print the public key of a private key, as the Rust bytes the app builds in.
    PublicKey {
        #[arg(long)]
        key: PathBuf,
    },
    /// Print the `upstreamDigest` of a pick from the tarball codeload serves for its commit,
    /// read with the same reader the app uses (so export-ignore and export-subst count).
    Digest {
        /// The `.tar.gz` downloaded from `https://codeload.github.com/<owner>/<repo>/tar.gz/<commit>`.
        #[arg(long)]
        archive: PathBuf,
        /// The pick's folder in the repository; the repository root when absent.
        #[arg(long)]
        path: Option<String>,
    },
}

pub fn run(command: Command) -> Result<()> {
    match command {
        Command::Sign {
            key,
            payload,
            output,
        } => {
            let seed = read_key(&key, &repo_root()?)?;
            let payload = fs::read_to_string(&payload)
                .with_context(|| format!("read {}", payload.display()))?;
            let signed = sign_catalog(payload.trim_end(), &seed)
                .map_err(|error| failure(EXIT_USAGE, error.to_string()))?;
            fs::write(&output, signed).with_context(|| format!("write {}", output.display()))?;
            println!("signed {}", output.display());
            Ok(())
        }
        Command::Digest { archive, path } => {
            let file =
                fs::File::open(&archive).with_context(|| format!("read {}", archive.display()))?;
            println!("{}", archive_digest(file, path.as_deref())?);
            Ok(())
        }
        Command::PublicKey { key } => {
            let seed = read_key(&key, &repo_root()?)?;
            let public =
                public_key_of(&seed).map_err(|error| failure(EXIT_USAGE, error.to_string()))?;
            println!("{}", encode_hex(&public));
            println!("{public:?}");
            Ok(())
        }
    }
}

fn archive_digest(archive: impl std::io::Read, path: Option<&str>) -> Result<String> {
    let path = path
        .map(UpstreamPath::parse)
        .transpose()
        .map_err(|error| failure(EXIT_USAGE, error.message))?;
    let files = read_tarball(archive, path.as_ref())
        .map_err(|error| failure(EXIT_USAGE, error.to_string()))?;
    Ok(upstream_digest(&files)
        .map_err(|error| failure(EXIT_USAGE, error.message))?
        .as_str()
        .to_owned())
}

fn read_key(path: &Path, root: &Path) -> Result<Vec<u8>> {
    let resolved = path
        .canonicalize()
        .with_context(|| format!("read {}", path.display()))?;
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    if resolved.starts_with(&root) {
        return Err(failure(
            EXIT_USAGE,
            "the private key must live outside the repository",
        ));
    }
    #[cfg(unix)]
    {
        let mode = std::os::unix::fs::PermissionsExt::mode(
            &fs::metadata(&resolved)
                .with_context(|| format!("read {}", path.display()))?
                .permissions(),
        );
        if mode & 0o077 != 0 {
            return Err(failure(
                EXIT_USAGE,
                "the private key must be readable by its owner only (chmod 600)",
            ));
        }
    }
    let bytes = fs::read(&resolved).with_context(|| format!("read {}", path.display()))?;
    if bytes.len() == 32 {
        return Ok(bytes);
    }
    let text = String::from_utf8_lossy(&bytes);
    decode_hex(text.trim())
        .filter(|seed| seed.len() == 32)
        .ok_or_else(|| {
            failure(
                EXIT_USAGE,
                "the key file must hold a 32-byte seed, raw or as 64 hex characters",
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn write_key(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
        use std::os::unix::fs::PermissionsExt as _;
        fs::write(path, bytes)?;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn a_key_inside_the_repository_or_readable_by_others_is_refused() -> Result<()> {
        let repository = tempfile::tempdir()?;
        let inside = repository.path().join("key");
        write_key(&inside, &[7_u8; 32], 0o600)?;
        assert_eq!(
            read_key(&inside, repository.path())
                .err()
                .map(|error| error.to_string())
                .as_deref(),
            Some("the private key must live outside the repository")
        );

        let outside = tempfile::tempdir()?;
        let key = outside.path().join("key");
        write_key(&key, "07".repeat(32).as_bytes(), 0o644)?;
        assert_eq!(
            read_key(&key, repository.path())
                .err()
                .map(|error| error.to_string())
                .as_deref(),
            Some("the private key must be readable by its owner only (chmod 600)"),
            "group and others can read it"
        );
        write_key(&key, "07".repeat(32).as_bytes(), 0o600)?;
        assert_eq!(read_key(&key, repository.path())?, vec![7_u8; 32]);
        Ok(())
    }

    #[test]
    fn digest_reads_the_tarball_as_the_app_does() -> Result<()> {
        use domain::upstream::UpstreamFile;
        use flate2::{Compression, write::GzEncoder};
        let mut builder = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        let mut header = tar::Header::new_gnu();
        header.set_size(8);
        header.set_mode(0o644);
        builder.append_data(&mut header, "skills-abc/notes/SKILL.md", &b"# Notes\n"[..])?;
        let bytes = builder.into_inner()?.finish()?;
        let expected = upstream_digest(&[UpstreamFile {
            path: "SKILL.md".into(),
            content: b"# Notes\n".to_vec(),
            executable: false,
        }])?;
        assert_eq!(
            archive_digest(bytes.as_slice(), Some("notes"))?,
            expected.as_str()
        );
        assert_eq!(
            archive_digest(bytes.as_slice(), Some("missing"))
                .err()
                .map(|error| error.to_string())
                .as_deref(),
            Some("the source folder is not in the archive")
        );
        Ok(())
    }
}
