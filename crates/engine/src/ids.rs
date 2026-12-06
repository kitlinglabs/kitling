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
    #[must_use]
    pub const fn from_u128(value: u128) -> Self {
        Self(Uuid::from_u128(value))
    }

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
    pub id: LibraryId,
    pub root: PathBuf,
}

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct OperationId(pub(crate) u64);

impl OperationId {
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Generation(pub(crate) u64);

impl Generation {
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    proptest::proptest! {
        #[test]
        fn library_identity_round_trips_through_its_canonical_text(value: u128) {
            let id = LibraryId::from_u128(value);
            let text = id.to_string();
            proptest::prop_assert_eq!(text.replace('-', ""), format!("{value:032x}"));
            proptest::prop_assert_eq!(
                text.split('-').map(str::len).collect::<Vec<_>>(),
                [8, 4, 4, 4, 12]
            );
            proptest::prop_assert_eq!(LibraryId::parse(&text), Ok(id));
        }
    }

    #[test]
    fn a_path_is_not_a_library_identity() {
        for path in ["/Users/me/Library/Kitling", ""] {
            assert_eq!(
                LibraryId::parse(path),
                Err(LibraryIdError {
                    value: path.to_owned()
                })
            );
        }
    }
}
