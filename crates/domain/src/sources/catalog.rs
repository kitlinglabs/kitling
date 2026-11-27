//! The Kitling catalog: Kitling picks, signed by Kitling.
//!
//! A catalog is a JSON list of reviewed entries, each pinned to one commit and `upstream_digest`
//! of a public repository. It travels as a signed envelope: the exact payload bytes plus an
//! Ed25519 signature over them. The app builds in two public keys, a primary and an offline
//! backup ([`CatalogKeys`]), and accepts a catalog signed by either; anything unsigned, signed by
//! another key, or malformed is refused whole ([`verify_catalog`]).
//!
//! Which catalog is current is the caller's decision (a newer `sequence` wins, and the bundled
//! catalog is the floor). An installed pick is offered an update only when the current catalog
//! moves its pin ([`CatalogEntry::pin`], read by the runtime's update check); the pick's own
//! repository moving does nothing. Nothing here reads a network or a filesystem.

use std::collections::BTreeSet;

use ring::signature::{ED25519, Ed25519KeyPair, KeyPair as _, UnparsedPublicKey};
use serde::{Deserialize, Serialize};

use crate::digest::{decode_hex, encode_hex};
use crate::errors::ValidationError;
use crate::identifiers::BundleDigest;
use crate::upstream::{
    CommitId, SourceUrl, UpstreamName, UpstreamPath, UpstreamPin, UpstreamSourceKind,
};

/// Largest catalog envelope accepted, in bytes.
pub const MAX_CATALOG_BYTES: u64 = 1024 * 1024;
/// Most entries one catalog may hold.
pub const MAX_CATALOG_ENTRIES: usize = 500;
/// Longest entry name, in characters.
const MAX_ENTRY_NAME_CHARS: usize = 64;
/// Longest one-line summary, in characters.
const MAX_ENTRY_SUMMARY_CHARS: usize = 140;
/// Longest licence identifier, in characters.
const MAX_LICENCE_CHARS: usize = 64;

/// The envelope format this app reads, also the domain-separation prefix of the signed message.
pub const CATALOG_FORMAT: &str = "kitling-catalog/1";

/// An Ed25519 public key, 32 bytes.
pub type CatalogPublicKey = [u8; 32];

/// The public keys a catalog may be signed by: a primary and an offline backup. A key that is
/// `None` accepts nothing, so an app built without real keys treats every catalog as unsigned.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CatalogKeys {
    pub primary: Option<CatalogPublicKey>,
    pub backup: Option<CatalogPublicKey>,
}

impl CatalogKeys {
    /// Whether any key is built in. With none, no catalog can ever be accepted.
    #[must_use]
    pub const fn any(&self) -> bool {
        self.primary.is_some() || self.backup.is_some()
    }

    /// Whether both the primary and the offline backup are built in, as a release needs.
    #[must_use]
    pub const fn both(&self) -> bool {
        self.primary.is_some() && self.backup.is_some()
    }

    fn configured(&self) -> impl Iterator<Item = &CatalogPublicKey> {
        self.primary.iter().chain(self.backup.iter())
    }
}

/// The category tab a pick is shown under.
#[derive(
    Clone, Copy, Debug, Default, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize,
)]
#[serde(rename_all = "kebab-case")]
pub enum CatalogCategory {
    /// The first tab.
    #[default]
    Writing,
    Research,
    Coding,
    Data,
    /// A category this app does not know (from a newer catalog); not shown.
    #[serde(other)]
    Other,
}

impl CatalogCategory {
    /// The tabs, in order.
    pub const SHOWN: [Self; 4] = [Self::Writing, Self::Research, Self::Coding, Self::Data];

    /// The tab label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Writing => "Writing",
            Self::Research => "Research",
            Self::Coding => "Coding",
            Self::Data => "Data",
            Self::Other => "Other",
        }
    }
}

/// One Kitling pick: what Kitling reviewed, pinned to one commit and digest.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogEntry {
    /// The entry's identity; it never changes while the entry exists.
    pub id: UpstreamName,
    /// Display text.
    pub name: String,
    /// One line of display text.
    pub summary: String,
    pub category: CatalogCategory,
    /// The repository, `https://` only (the archive is fetched over HTTPS).
    pub source: SourceUrl,
    /// The folder in the repository; the repository root when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<UpstreamPath>,
    pub commit: CommitId,
    pub upstream_digest: BundleDigest,
    pub licence: String,
    /// The day Kitling reviewed this pin, `YYYY-MM-DD`.
    pub reviewed: String,
}

impl CatalogEntry {
    /// The source kind an install of this pick records.
    #[must_use]
    pub fn source_kind(&self) -> UpstreamSourceKind {
        UpstreamSourceKind::KitlingCatalog {
            entry: self.id.clone(),
        }
    }

    /// The pin Kitling reviewed.
    #[must_use]
    pub fn pin(&self) -> UpstreamPin {
        UpstreamPin {
            commit: self.commit.clone(),
            upstream_digest: self.upstream_digest.clone(),
        }
    }

    fn validate(&self) -> Result<(), ValidationError> {
        let text = |value: &str, max: usize, field: &str| {
            let length = value.chars().count();
            if length == 0 || length > max || value.chars().any(char::is_control) {
                Err(ValidationError::new(
                    format!("A catalog entry {field} must be 1 to {max} plain characters"),
                    field,
                ))
            } else {
                Ok(())
            }
        };
        text(&self.name, MAX_ENTRY_NAME_CHARS, "name")?;
        text(&self.summary, MAX_ENTRY_SUMMARY_CHARS, "summary")?;
        text(&self.licence, MAX_LICENCE_CHARS, "licence")?;
        if !self.source.as_str().starts_with("https://") {
            return Err(ValidationError::new(
                "A catalog entry's source must be https",
                "source",
            ));
        }
        if !is_date(&self.reviewed) {
            return Err(ValidationError::new(
                "A catalog entry's review date must be YYYY-MM-DD",
                "reviewed",
            ));
        }
        Ok(())
    }
}

/// A verified catalog.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Catalog {
    /// Increases with every published catalog; a lower one is a replay and is ignored.
    pub sequence: u64,
    /// The day it was published, `YYYY-MM-DD`.
    pub published: String,
    pub entries: Vec<CatalogEntry>,
}

impl Catalog {
    /// The empty catalog: what an app shows when no signed catalog is available.
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            sequence: 0,
            published: String::new(),
            entries: Vec::new(),
        }
    }

    /// The entry `id`.
    #[must_use]
    pub fn entry(&self, id: &UpstreamName) -> Option<&CatalogEntry> {
        self.entries.iter().find(|entry| &entry.id == id)
    }

    /// The entries of one category, in catalog order.
    pub fn in_category(&self, category: CatalogCategory) -> impl Iterator<Item = &CatalogEntry> {
        self.entries
            .iter()
            .filter(move |entry| entry.category == category)
    }

    fn validate(&self) -> Result<(), ValidationError> {
        if self.entries.len() > MAX_CATALOG_ENTRIES {
            return Err(ValidationError::new(
                format!("A catalog holds at most {MAX_CATALOG_ENTRIES} entries"),
                "entries",
            ));
        }
        if !is_date(&self.published) {
            return Err(ValidationError::new(
                "A catalog's publication date must be YYYY-MM-DD",
                "published",
            ));
        }
        let mut ids = BTreeSet::new();
        for entry in &self.entries {
            entry.validate()?;
            if !ids.insert(&entry.id) {
                return Err(ValidationError::new("A catalog entry id is repeated", "id"));
            }
        }
        Ok(())
    }
}

fn is_date(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 10
        && bytes.iter().enumerate().all(|(index, byte)| match index {
            4 | 7 => *byte == b'-',
            _ => byte.is_ascii_digit(),
        })
}

/// The signed envelope a catalog travels in.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SignedCatalog {
    format: String,
    /// The exact catalog JSON the signature covers.
    payload: String,
    /// Lowercase hex of the 64-byte Ed25519 signature; empty when unsigned.
    signature: String,
}

/// Why a catalog is refused. Every refusal ignores the whole catalog.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum CatalogError {
    #[error("the catalog is larger than {MAX_CATALOG_BYTES} bytes")]
    TooLarge,
    #[error("the catalog is not a signed catalog")]
    Malformed,
    #[error("the catalog is not signed")]
    Unsigned,
    #[error("the catalog is not signed by Kitling")]
    BadSignature,
    #[error("the catalog is invalid: {0}")]
    Invalid(String),
}

/// The message a catalog signature covers: the format, a newline, then the payload bytes, so a
/// signature over anything else never verifies as a catalog.
fn signed_message(payload: &str) -> Vec<u8> {
    let mut message = Vec::with_capacity(CATALOG_FORMAT.len() + 1 + payload.len());
    message.extend_from_slice(CATALOG_FORMAT.as_bytes());
    message.push(b'\n');
    message.extend_from_slice(payload.as_bytes());
    message
}

/// Verifies a signed catalog envelope against `keys` and parses its payload.
///
/// # Errors
///
/// Refuses an envelope over [`MAX_CATALOG_BYTES`], one that is not a `kitling-catalog/1`
/// envelope, an unsigned one, one signed by neither key, and a payload that fails validation.
pub fn verify_catalog(bytes: &[u8], keys: &CatalogKeys) -> Result<Catalog, CatalogError> {
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_CATALOG_BYTES {
        return Err(CatalogError::TooLarge);
    }
    let envelope: SignedCatalog =
        serde_json::from_slice(bytes).map_err(|_| CatalogError::Malformed)?;
    if envelope.format != CATALOG_FORMAT {
        return Err(CatalogError::Malformed);
    }
    if envelope.signature.is_empty() {
        return Err(CatalogError::Unsigned);
    }
    let signature = decode_hex(&envelope.signature)
        .filter(|signature| signature.len() == 64)
        .ok_or(CatalogError::BadSignature)?;
    let message = signed_message(&envelope.payload);
    if !keys.configured().any(|key| {
        UnparsedPublicKey::new(&ED25519, key)
            .verify(&message, &signature)
            .is_ok()
    }) {
        return Err(CatalogError::BadSignature);
    }
    let catalog: Catalog = serde_json::from_str(&envelope.payload)
        .map_err(|error| CatalogError::Invalid(error.to_string()))?;
    catalog
        .validate()
        .map_err(|error| CatalogError::Invalid(error.message))?;
    Ok(catalog)
}

/// Why a catalog cannot be signed.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum CatalogSignError {
    #[error("the private key is not a 32-byte Ed25519 seed")]
    BadKey,
    #[error("the catalog is invalid: {0}")]
    Invalid(String),
}

/// Signs catalog JSON with the Ed25519 private key `seed`, returning the envelope bytes. The
/// payload is validated first, so a signed catalog always verifies.
///
/// Used by `cargo xtask catalog sign` (with a key the maintainer keeps offline) and by tests
/// (with a fixed test seed). No production private key is ever stored in this repository.
///
/// # Errors
///
/// Refuses an invalid payload or key.
pub fn sign_catalog(payload: &str, seed: &[u8]) -> Result<Vec<u8>, CatalogSignError> {
    let catalog: Catalog = serde_json::from_str(payload)
        .map_err(|error| CatalogSignError::Invalid(error.to_string()))?;
    catalog
        .validate()
        .map_err(|error| CatalogSignError::Invalid(error.message))?;
    let pair = Ed25519KeyPair::from_seed_unchecked(seed).map_err(|_| CatalogSignError::BadKey)?;
    let signature = pair.sign(&signed_message(payload));
    serde_json::to_vec_pretty(&SignedCatalog {
        format: CATALOG_FORMAT.to_owned(),
        payload: payload.to_owned(),
        signature: encode_hex(signature.as_ref()),
    })
    .map_err(|error| CatalogSignError::Invalid(error.to_string()))
}

/// The public key of the Ed25519 private key `seed`.
///
/// # Errors
///
/// Refuses a seed that is not 32 bytes.
pub fn public_key_of(seed: &[u8]) -> Result<CatalogPublicKey, CatalogSignError> {
    let pair = Ed25519KeyPair::from_seed_unchecked(seed).map_err(|_| CatalogSignError::BadKey)?;
    pair.public_key()
        .as_ref()
        .try_into()
        .map_err(|_| CatalogSignError::BadKey)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PRIMARY_SEED: [u8; 32] = [1; 32];
    const BACKUP_SEED: [u8; 32] = [2; 32];
    const OTHER_SEED: [u8; 32] = [3; 32];

    fn keys() -> CatalogKeys {
        CatalogKeys {
            primary: Some(public_key_of(&PRIMARY_SEED).unwrap_or_default()),
            backup: Some(public_key_of(&BACKUP_SEED).unwrap_or_default()),
        }
    }

    fn payload(sequence: u64, commit: char) -> String {
        serde_json::json!({
            "sequence": sequence,
            "published": "2026-10-31",
            "entries": [{
                "id": "release-notes",
                "name": "Release notes",
                "summary": "Writes release notes from merged changes.",
                "category": "writing",
                "source": "https://github.com/acme/skills",
                "path": "skills/release-notes",
                "commit": commit.to_string().repeat(40),
                "upstreamDigest": format!("sha256:{}", "0".repeat(64)),
                "licence": "MIT",
                "reviewed": "2026-10-30"
            }]
        })
        .to_string()
    }

    fn signed(sequence: u64, commit: char, seed: &[u8]) -> Vec<u8> {
        sign_catalog(&payload(sequence, commit), seed).unwrap_or_default()
    }

    #[test]
    fn a_catalog_signed_by_either_key_verifies() -> Result<(), CatalogError> {
        for seed in [PRIMARY_SEED, BACKUP_SEED] {
            let catalog = verify_catalog(&signed(4, 'a', &seed), &keys())?;
            assert_eq!(catalog.sequence, 4);
            assert_eq!(catalog.entries[0].category, CatalogCategory::Writing);
        }
        Ok(())
    }

    #[test]
    fn a_catalog_signed_by_any_other_key_or_unsigned_is_refused() {
        assert_eq!(
            verify_catalog(&signed(4, 'a', &OTHER_SEED), &keys()),
            Err(CatalogError::BadSignature)
        );
        let unsigned = serde_json::json!({
            "format": CATALOG_FORMAT,
            "payload": payload(4, 'a'),
            "signature": ""
        })
        .to_string();
        assert_eq!(
            verify_catalog(unsigned.as_bytes(), &keys()),
            Err(CatalogError::Unsigned)
        );
        let placeholder = CatalogKeys {
            primary: None,
            backup: None,
        };
        assert_eq!(
            verify_catalog(&signed(4, 'a', &PRIMARY_SEED), &placeholder),
            Err(CatalogError::BadSignature),
            "an app without real keys accepts no catalog"
        );
    }

    #[test]
    fn a_tampered_payload_fails_its_signature() -> Result<(), Box<dyn std::error::Error>> {
        let mut envelope: serde_json::Value =
            serde_json::from_slice(&signed(4, 'a', &PRIMARY_SEED))?;
        let tampered = payload(4, 'b');
        envelope["payload"] = serde_json::Value::String(tampered);
        assert_eq!(
            verify_catalog(envelope.to_string().as_bytes(), &keys()),
            Err(CatalogError::BadSignature)
        );
        Ok(())
    }

    #[test]
    fn oversized_malformed_and_invalid_catalogs_are_refused() {
        let huge = vec![b' '; usize::try_from(MAX_CATALOG_BYTES).unwrap_or(0) + 1];
        assert_eq!(verify_catalog(&huge, &keys()), Err(CatalogError::TooLarge));
        assert_eq!(verify_catalog(b"{}", &keys()), Err(CatalogError::Malformed));
        let insecure = payload(4, 'a').replace("https://github.com", "ssh://github.com");
        assert!(matches!(
            sign_catalog(&insecure, &PRIMARY_SEED),
            Err(CatalogSignError::Invalid(_))
        ));
    }

    #[test]
    fn an_unknown_category_is_kept_but_not_shown() -> Result<(), CatalogError> {
        let payload = payload(4, 'a').replace("\"writing\"", "\"music\"");
        let bytes = sign_catalog(&payload, &PRIMARY_SEED)
            .map_err(|error| CatalogError::Invalid(error.to_string()))?;
        let catalog = verify_catalog(&bytes, &keys())?;
        assert_eq!(catalog.entries[0].category, CatalogCategory::Other);
        assert!(!CatalogCategory::SHOWN.contains(&CatalogCategory::Other));
        Ok(())
    }
}
