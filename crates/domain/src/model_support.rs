//! Shared serde and validation helpers for the domain model Modules.

use serde::Deserialize;

use crate::errors::ValidationError;

pub fn deserialize_required_nullable<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer)
}

pub fn deserialize_optional_non_null<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

macro_rules! string_enum {
    ($name:ident { $($variant:ident => $wire:literal),+ $(,)? }) => {
        #[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
        pub enum $name {
            $(#[serde(rename = $wire)] $variant),+
        }

        impl $name {
            /// Returns the stable wire value of this variant.
            #[must_use]
            pub const fn wire_value(self) -> &'static str {
                match self {
                    $(Self::$variant => $wire),+
                }
            }

            /// Parses a stable wire value, returning `None` for an unknown one.
            #[must_use]
            pub fn from_wire(value: &str) -> Option<Self> {
                match value {
                    $($wire => Some(Self::$variant),)+
                    _ => None,
                }
            }
        }
    };
}

pub fn validate_text_field(
    value: &str,
    field: &'static str,
    max_bytes: usize,
) -> Result<(), ValidationError> {
    if value.len() > max_bytes || value.contains('\0') {
        return Err(ValidationError::new(
            "Text field exceeds the size limit",
            field,
        ));
    }
    Ok(())
}

pub fn validate_timestamp(value: &str, field: &'static str) -> Result<(), ValidationError> {
    if value.trim().is_empty() || value.len() > 128 || value.contains('\0') {
        return Err(ValidationError::new("Timestamp is invalid", field));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::installation::InstallationStatus;
    use crate::resource::{ResourceKind, Scope, SourceStatus};

    #[test]
    fn wire_values_parse_back_to_their_variant() {
        for kind in [
            ResourceKind::Skill,
            ResourceKind::Agent,
            ResourceKind::Command,
            ResourceKind::Instruction,
        ] {
            assert_eq!(ResourceKind::from_wire(kind.wire_value()), Some(kind));
        }
        assert_eq!(Scope::from_wire("project"), Some(Scope::Project));
        assert_eq!(
            SourceStatus::from_wire("in-sync"),
            Some(SourceStatus::InSync)
        );
        assert_eq!(
            InstallationStatus::from_wire("not-installed"),
            Some(InstallationStatus::NotInstalled)
        );
        assert_eq!(ResourceKind::from_wire("Skill"), None);
        assert_eq!(Scope::from_wire(""), None);
    }
}
