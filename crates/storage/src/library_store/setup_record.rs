//! What Undo setup needs, recorded before Kitling first writes at a path, and the versions the
//! person chose in Setup before anything was written. Machine-local, never exported.

use super::{LibraryError, LibraryStore, SqliteResultExt as _, meta_get, meta_set};
use domain::resource::ResourceKind;
use engine::setup::{KeptVersion, SetupChoice};
use std::collections::{BTreeMap, BTreeSet};

const SETUP_RECORD_KEY: &str = "setup_record";
const SETUP_CHOICES_KEY: &str = "setup_choices";
const REFUSED_CHOICES_KEY: &str = "setup_choices_refused";
const KEPT_VERSIONS_KEY: &str = "setup_kept_versions";

#[derive(Clone, Debug, Default, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct SetupRecord {
    /// The person's files and folders Kitling delivers at, by path.
    pub found: BTreeMap<String, FoundItem>,
    /// Copies the person has edited since Kitling last wrote them, whose edit is in the Library.
    pub edited: BTreeSet<String>,
    /// Folders Kitling made to deliver into.
    pub created_folders: BTreeSet<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct FoundItem {
    /// Whether an exact copy is kept: made before Kitling first changes the item.
    pub saved: bool,
    /// Whether Kitling moved the item away since: what is at its path now came later, and the
    /// copy kept is still the original.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub moved: bool,
    /// Where undoing keeps that copy for good, since what replaced the item was edited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original: Option<String>,
}

impl LibraryStore {
    pub fn setup_record(&self) -> Result<SetupRecord, LibraryError> {
        self.setup_value(SETUP_RECORD_KEY)
    }

    pub fn record_setup(&self, record: &SetupRecord) -> Result<(), LibraryError> {
        self.set_setup_value(SETUP_RECORD_KEY, record)
    }

    pub fn setup_choices(&self) -> Result<Vec<SetupChoice>, LibraryError> {
        self.setup_value(SETUP_CHOICES_KEY)
    }

    pub fn record_setup_choices(&self, choices: &[SetupChoice]) -> Result<(), LibraryError> {
        self.set_setup_value(SETUP_CHOICES_KEY, choices)
    }

    /// The choices that can't be carried out: another item has a folder they are about.
    pub fn refused_setup_choices(&self) -> Result<Vec<SetupChoice>, LibraryError> {
        self.setup_value(REFUSED_CHOICES_KEY)
    }

    pub fn record_refused_setup_choices(
        &self,
        choices: &[SetupChoice],
    ) -> Result<(), LibraryError> {
        self.set_setup_value(REFUSED_CHOICES_KEY, choices)
    }

    /// The versions the person kept as items of their own, which stay theirs whatever they hold.
    pub fn kept_versions(&self) -> Result<Vec<(ResourceKind, KeptVersion)>, LibraryError> {
        self.setup_value(KEPT_VERSIONS_KEY)
    }

    pub fn record_kept_versions(
        &self,
        kept: &[(ResourceKind, KeptVersion)],
    ) -> Result<(), LibraryError> {
        self.set_setup_value(KEPT_VERSIONS_KEY, kept)
    }

    /// An unreadable record is an error, never an empty one: what it keeps can't be found again.
    fn setup_value<T: Default + serde::de::DeserializeOwned>(
        &self,
        key: &str,
    ) -> Result<T, LibraryError> {
        meta_get(&self.connection, key)
            .context("read the Setup record")?
            .map_or_else(
                || Ok(T::default()),
                |value| {
                    serde_json::from_str(&value).map_err(|error| {
                        LibraryError::Invalid(format!("the Setup record is unreadable: {error}"))
                    })
                },
            )
    }

    fn set_setup_value<T: serde::Serialize + ?Sized>(
        &self,
        key: &str,
        value: &T,
    ) -> Result<(), LibraryError> {
        let value = serde_json::to_string(value).map_err(|error| {
            LibraryError::Invalid(format!("the Setup record is not serializable: {error}"))
        })?;
        meta_set(&self.connection, key, &value).context("record Setup")
    }

    pub fn has_user_installations(&self) -> Result<bool, LibraryError> {
        self.connection
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM installations WHERE scope = 'user')",
                [],
                |row| row.get(0),
            )
            .context("look for copies in user folders")
    }
}
