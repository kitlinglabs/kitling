//! Stable identities for libraries, admitted operations, and refresh generations.

use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

use uuid::Uuid;

/// The stable identity of one local `Kitling` library.
///
/// The identity is the UUID generated when the library was created (stored in
/// `workspace_meta.library_uuid`). It is independent of where the library lives on disk: moving
/// or renaming the library directory keeps its identity. Callers obtain it from storage when the
/// library is opened and carry the data-root path separately in a [`LibraryLocation`].
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct LibraryId(Uuid);

impl LibraryId {
    /// Builds a deterministic identity, for fixtures and tests.
    #[must_use]
    pub const fn from_u128(value: u128) -> Self {
        Self(Uuid::from_u128(value))
    }

    /// Parses a stored library identity.
    ///
    /// # Errors
    ///
    /// Returns [`LibraryIdError`] when the value is not a UUID.
    pub fn parse(value: &str) -> Result<Self, LibraryIdError> {
        Uuid::parse_str(value)
            .map(Self)
            .map_err(|_| LibraryIdError {
                value: value.chars().take(64).collect(),
            })
    }
}

impl fmt::Display for LibraryId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0.hyphenated(), formatter)
    }
}

impl FromStr for LibraryId {
    type Err = LibraryIdError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::parse(value)
    }
}

/// A stored library identity that is not a UUID.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[error("library identity is not a UUID: {value:?}")]
pub struct LibraryIdError {
    value: String,
}

/// Where one identified library lives on this machine.
///
/// The identity is stable; the root is a machine-local observation that may change when the
/// library directory moves.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct LibraryLocation {
    /// Stable library identity.
    pub id: LibraryId,
    /// Local data-root directory holding the library database and canonical bundles.
    pub root: PathBuf,
}

/// The monotonically increasing identity of one admitted operation.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct OperationId(pub(crate) u64);

impl OperationId {
    /// Returns the numeric operation identity.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// The generation of a refresh/read model request.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Generation(pub(crate) u64);

impl Generation {
    /// Returns the numeric generation.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn library_identity_round_trips_through_its_canonical_text() {
        let id = LibraryId::from_u128(0x0123_4567_89ab_cdef_0123_4567_89ab_cdef);
        assert_eq!(id.to_string(), "01234567-89ab-cdef-0123-456789abcdef");
        assert_eq!(LibraryId::parse(&id.to_string()), Ok(id));
    }

    #[test]
    fn a_path_is_not_a_library_identity() {
        assert!(LibraryId::parse("/Users/me/Library/Kitling").is_err());
        assert!(LibraryId::parse("").is_err());
    }
}
