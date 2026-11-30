use std::{fmt, str::FromStr};

use serde::{Deserialize, Serialize};

use crate::errors::ValidationError;

macro_rules! str_equality {
    ($name:ident) => {
        impl PartialEq<str> for $name {
            fn eq(&self, other: &str) -> bool {
                self.as_str() == other
            }
        }

        impl PartialEq<&str> for $name {
            fn eq(&self, other: &&str) -> bool {
                self.as_str() == *other
            }
        }

        impl PartialEq<String> for $name {
            fn eq(&self, other: &String) -> bool {
                self.as_str() == other
            }
        }

        impl PartialEq<$name> for str {
            fn eq(&self, other: &$name) -> bool {
                self == other.as_str()
            }
        }

        impl PartialEq<$name> for &str {
            fn eq(&self, other: &$name) -> bool {
                *self == other.as_str()
            }
        }

        impl PartialEq<$name> for String {
            fn eq(&self, other: &$name) -> bool {
                self == other.as_str()
            }
        }

        impl std::borrow::Borrow<str> for $name {
            fn borrow(&self) -> &str {
                self.as_str()
            }
        }

        // Identities debug-print as their string value so diagnostics and golden dumps are
        // independent of the newtype wrapper.
        impl fmt::Debug for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt::Debug::fmt(self.as_str(), formatter)
            }
        }

        impl From<$name> for String {
            fn from(value: $name) -> Self {
                value.0
            }
        }

        impl PartialEq<$name> for &$name {
            fn eq(&self, other: &$name) -> bool {
                *self == other
            }
        }

        impl AsRef<std::path::Path> for $name {
            fn as_ref(&self) -> &std::path::Path {
                std::path::Path::new(self.as_str())
            }
        }

        impl std::ops::Deref for $name {
            type Target = str;

            fn deref(&self) -> &str {
                self.as_str()
            }
        }
    };
}

macro_rules! validated_id {
    ($name:ident, $field:literal) => {
        #[derive(Clone, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
        #[serde(try_from = "String")]
        pub struct $name(String);

        impl $name {
            /// Validates and constructs an identifier from an external value.
            ///
            /// # Errors
            ///
            /// Returns an error when the value is empty, too long, or contains a character
            /// outside the identifier alphabet.
            pub fn try_new(value: impl Into<String>) -> Result<Self, ValidationError> {
                let value = value.into();
                if value.is_empty()
                    || value.len() > 128
                    || !value.bytes().all(|byte| {
                        byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b':')
                    })
                {
                    return Err(ValidationError::new(
                        concat!(stringify!($name), " is not a safe identifier"),
                        $field,
                    ));
                }
                Ok(Self(value))
            }

            /// Constructs an identifier from a test literal.
            ///
            /// Test-only: production code parses with [`Self::try_new`] (or `TryFrom`/`FromStr`)
            /// so an invalid identity is a recoverable validation error instead of a panic.
            #[cfg(test)]
            #[must_use]
            pub fn new(value: impl Into<String>) -> Self {
                Self::try_new(value).expect(concat!("invalid ", stringify!($name)))
            }

            /// Wraps a value this crate has just constructed in the identifier alphabet.
            #[allow(dead_code)]
            pub(crate) const fn from_trusted(value: String) -> Self {
                Self(value)
            }

            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl TryFrom<String> for $name {
            type Error = ValidationError;

            fn try_from(value: String) -> Result<Self, Self::Error> {
                Self::try_new(value)
            }
        }

        impl FromStr for $name {
            type Err = ValidationError;

            fn from_str(value: &str) -> Result<Self, Self::Err> {
                Self::try_new(value)
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                self.as_str()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str(self.as_str())
            }
        }

        str_equality!($name);
    };
}

validated_id!(ResourceId, "resourceId");
validated_id!(PromptId, "promptId");
validated_id!(ContextCollectionId, "contextCollectionId");
validated_id!(ContextDocumentId, "contextDocumentId");
validated_id!(ContextFileId, "contextFileId");
validated_id!(SourceId, "sourceId");
validated_id!(TargetId, "targetId");
validated_id!(ProjectId, "projectId");

/// The separator in a Project Target's id, between its Harness and its Project.
const PROJECT_TARGET_SEPARATOR: &str = ":project:";

impl TargetId {
    /// The id of a Harness's Target: `<harness wire id>:<scope>:<identity>`, where a Project
    /// Target's identity is its Project's id.
    ///
    /// # Errors
    ///
    /// Returns an error when the id is not a safe identifier.
    pub fn for_harness(
        harness_wire_id: &str,
        scope: crate::resource::Scope,
        identity: &str,
    ) -> Result<Self, ValidationError> {
        Self::try_new(format!(
            "{harness_wire_id}:{}:{identity}",
            scope.wire_value()
        ))
    }

    /// The Project a Project Target belongs to, read from its id; `None` for a user Target.
    #[must_use]
    pub fn project_id(&self) -> Option<&str> {
        self.0
            .split_once(PROJECT_TARGET_SEPARATOR)
            .map(|(_, project_id)| project_id)
    }
}
validated_id!(InstallationId, "installationId");
validated_id!(DraftId, "draftId");
validated_id!(RevisionId, "revisionId");
validated_id!(DeviceId, "deviceId");
validated_id!(UpstreamSourceId, "upstreamSourceId");

/// Monotonically increasing generation of one recoverable Resource draft.
///
/// The upper bound matches `SQLite`'s signed `INTEGER` representation so every valid domain value
/// has a lossless persistence representation.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct DraftGeneration(u64);

impl DraftGeneration {
    /// Validates and constructs a draft generation.
    ///
    /// # Errors
    ///
    /// Returns an error when the value cannot be represented by `SQLite`'s signed `INTEGER` type.
    pub fn try_new(value: u64) -> Result<Self, ValidationError> {
        if value > i64::MAX as u64 {
            return Err(ValidationError::new(
                "Draft generation exceeds the supported range",
                "generation",
            ));
        }
        Ok(Self(value))
    }

    /// Returns the persisted numeric generation.
    #[must_use]
    pub const fn value(self) -> u64 {
        self.0
    }

    /// Advances the generation without allowing the persistence representation to overflow.
    ///
    /// # Errors
    ///
    /// Returns an error when this generation is already at the supported maximum.
    pub fn checked_next(self) -> Result<Self, ValidationError> {
        self.0
            .checked_add(1)
            .ok_or_else(|| ValidationError::new("Draft generation overflowed", "generation"))
            .and_then(Self::try_new)
    }
}

impl TryFrom<u64> for DraftGeneration {
    type Error = ValidationError;

    fn try_from(value: u64) -> Result<Self, Self::Error> {
        Self::try_new(value)
    }
}

impl From<DraftGeneration> for u64 {
    fn from(value: DraftGeneration) -> Self {
        value.value()
    }
}

impl<'de> Deserialize<'de> for DraftGeneration {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = u64::deserialize(deserializer)?;
        Self::try_new(value).map_err(serde::de::Error::custom)
    }
}

#[derive(Clone, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(try_from = "String")]
pub struct CanonicalRelativePath(String);

impl CanonicalRelativePath {
    /// Validates and constructs a relative path from an external value.
    ///
    /// # Errors
    ///
    /// Returns an error when the value is empty, absolute, contains traversal components, or
    /// exceeds the maximum path length.
    pub fn try_new(value: impl Into<String>) -> Result<Self, ValidationError> {
        let value = value.into();
        if !Self::is_valid(&value) {
            return Err(ValidationError::new(
                "Canonical relative path is unsafe",
                "relativePath",
            ));
        }
        Ok(Self(value))
    }

    /// Returns whether `value` is a safe canonical relative path.
    ///
    /// `Path::components` silently normalizes `a//b` and `a/./b`, so segments are also checked
    /// textually: every `/`-separated segment must be a non-empty normal name.
    #[must_use]
    pub fn is_valid(value: &str) -> bool {
        let path = std::path::Path::new(value);
        !(value.is_empty()
            || value.len() > 4_096
            || value.contains('\0')
            || path.is_absolute()
            || value
                .split('/')
                .any(|segment| segment.is_empty() || segment == "." || segment == "..")
            || path
                .components()
                .any(|component| !matches!(component, std::path::Component::Normal(_))))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The validated path, unwrapped.
    #[must_use]
    pub fn into_string(self) -> String {
        self.0
    }
}

impl TryFrom<String> for CanonicalRelativePath {
    type Error = ValidationError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::try_new(value)
    }
}

impl FromStr for CanonicalRelativePath {
    type Err = ValidationError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::try_new(value)
    }
}

impl AsRef<str> for CanonicalRelativePath {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for CanonicalRelativePath {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// A content digest of one Resource bundle manifest.
///
/// Values are either `sha256:<64 lowercase hex>` (the canonical V1 scheme written for every new
/// or changed bundle) or a legacy opaque digest persisted before V1. Construction and
/// verification live in [`crate::bundle_digest`].
#[derive(Clone, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(try_from = "String")]
pub struct BundleDigest(String);

impl BundleDigest {
    /// Constructs a digest from a test literal.
    ///
    /// # Panics
    ///
    /// Panics when the literal is invalid.
    #[cfg(test)]
    #[must_use]
    pub fn new(value: &str) -> Self {
        Self::try_new(value).unwrap_or_else(|error| panic!("invalid BundleDigest: {error}"))
    }

    pub(crate) const fn from_trusted(value: String) -> Self {
        Self(value)
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The validated digest, unwrapped.
    #[must_use]
    pub fn into_string(self) -> String {
        self.0
    }
}

impl TryFrom<String> for BundleDigest {
    type Error = ValidationError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::try_new(value)
    }
}

impl FromStr for BundleDigest {
    type Err = ValidationError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::try_new(value)
    }
}

impl AsRef<str> for BundleDigest {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for BundleDigest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// A validated user-facing resource name.
#[derive(Clone, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(try_from = "String")]
pub struct ResourceName(String);

impl ResourceName {
    /// Normalizes an authored Resource name while preserving the broader import contract.
    ///
    /// # Errors
    ///
    /// Rejects names with fewer than two characters after trimming, a line break or other control
    /// character, or more than 512 bytes. Imported names may still use [`Self::try_new`].
    pub fn for_authoring(value: &str) -> Result<Self, ValidationError> {
        let value = value.trim();
        if value.chars().take(2).count() < 2 {
            return Err(ValidationError::new(
                "Name must contain at least two characters",
                "name",
            ));
        }
        if value.chars().any(char::is_control) {
            return Err(ValidationError::new(
                "Name can't contain line breaks or control characters",
                "name",
            ));
        }
        Self::try_new(value)
    }

    /// Validates and constructs a resource name.
    ///
    /// # Errors
    ///
    /// Returns an error when the name is empty, too long, or contains a NUL byte.
    pub fn try_new(value: impl Into<String>) -> Result<Self, ValidationError> {
        let value = value.into();
        if value.trim().is_empty() || value.len() > 512 || value.contains('\0') {
            return Err(ValidationError::new("Resource name is invalid", "name"));
        }
        Ok(Self(value))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The validated name, unwrapped.
    #[must_use]
    pub fn into_string(self) -> String {
        self.0
    }
}

impl TryFrom<String> for ResourceName {
    type Error = ValidationError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::try_new(value)
    }
}

impl AsRef<str> for ResourceName {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for ResourceName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// A validated stable slug used for resource identity in user-facing paths.
#[derive(Clone, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(try_from = "String")]
pub struct ResourceSlug(String);

impl ResourceSlug {
    /// Maximum UTF-8 bytes of a Resource slug.
    pub const MAX_BYTES: usize = 256;

    /// Constructs a slug from a test literal.
    ///
    /// # Panics
    ///
    /// Panics when the literal is invalid.
    #[cfg(test)]
    #[must_use]
    pub fn new(value: &str) -> Self {
        Self::try_new(value).unwrap_or_else(|error| panic!("invalid ResourceSlug: {error}"))
    }

    /// Wraps a slug this crate has just constructed in the slug alphabet.
    pub(crate) const fn from_trusted(value: String) -> Self {
        Self(value)
    }

    /// Longest slug Kitling derives for a Resource it creates or renames: the Agent Skills `name`
    /// limit, which Claude Code and the other harnesses following that spec enforce.
    pub const MAX_INVOCATION_BYTES: usize = 64;

    /// Whether `name` has an ASCII letter or digit, so its slug spells the name rather than
    /// [`slugify`](crate::resource::slugify)'s `resource-<hash>` fallback (as for `你好`).
    #[must_use]
    pub fn follows_name(name: &str) -> bool {
        name.chars()
            .any(|character| character.is_ascii_alphanumeric())
    }

    /// The slug a `kind` named `name` is delivered under when Kitling derives it: the folder and
    /// the `name:` a harness invokes it by. The display name stays free; this is the identifier.
    ///
    /// It is [`slugify`](crate::resource::slugify)'s slug (lowercase ASCII letters and digits,
    /// single `-` between them), then:
    /// - a slug starting with a digit gets the kind as its first word (`2fa helper` →
    ///   `skill-2fa-helper`), so the identifier starts with a letter;
    /// - a slug over [`Self::MAX_INVOCATION_BYTES`] is cut at its last `-` within the limit, or
    ///   at the limit when its first word alone is longer.
    ///
    /// Two long names sharing their first 64 bytes of slug derive the same slug here; Kitling
    /// tells them apart with [`Self::with_invocation_suffix`] (see [`Self::invocation_is_cut`]).
    #[must_use]
    pub fn for_invocation(name: &str, kind: crate::resource::ResourceKind) -> Self {
        let mut slug = Self::uncut_invocation(name, kind);
        let limit = Self::MAX_INVOCATION_BYTES;
        if slug.len() > limit {
            // ASCII only, so every byte index is a character boundary.
            let cut = if slug.as_bytes()[limit] == b'-' {
                limit
            } else {
                slug[..limit].rfind('-').unwrap_or(limit)
            };
            slug.truncate(cut);
        }
        Self(slug)
    }

    /// Whether [`Self::for_invocation`] cut `name`'s slug to fit the limit, so another name may
    /// derive the same slug while naming something else.
    #[must_use]
    pub fn invocation_is_cut(name: &str, kind: crate::resource::ResourceKind) -> bool {
        Self::uncut_invocation(name, kind).len() > Self::MAX_INVOCATION_BYTES
    }

    /// This slug with `-<n>` appended, cut further (and any trailing `-` dropped) so the whole
    /// stays within [`Self::MAX_INVOCATION_BYTES`].
    #[must_use]
    pub fn with_invocation_suffix(&self, n: u32) -> Self {
        let suffix = format!("-{n}");
        let end = Self::MAX_INVOCATION_BYTES
            .saturating_sub(suffix.len())
            .min(self.0.len());
        // Slugs are ASCII, so every byte index is a character boundary.
        Self(format!("{}{suffix}", self.0[..end].trim_end_matches('-')))
    }

    fn uncut_invocation(name: &str, kind: crate::resource::ResourceKind) -> String {
        let slug = crate::resource::slugify(name).into_string();
        if slug.starts_with(|character: char| character.is_ascii_digit()) {
            format!("{}-{slug}", kind.wire_value())
        } else {
            slug
        }
    }

    /// The slug an edit naming this slug's Resource `name` leaves it with: this slug while the
    /// name still [`slugify`](crate::resource::slugify)s to it, so a Resource adopted from a
    /// harness folder (whose slug may start with a digit or run past the limit) keeps that
    /// folder; otherwise [`Self::for_invocation`].
    #[must_use]
    pub fn after_rename(&self, name: &str, kind: crate::resource::ResourceKind) -> Self {
        if crate::resource::slugify(name) == *self {
            return self.clone();
        }
        Self::for_invocation(name, kind)
    }

    /// Validates and constructs a resource slug.
    ///
    /// # Errors
    ///
    /// Returns an error when the slug is empty, too long, or contains characters outside the
    /// lowercase slug alphabet.
    pub fn try_new(value: impl Into<String>) -> Result<Self, ValidationError> {
        let value = value.into();
        if value.is_empty()
            || value.len() > Self::MAX_BYTES
            || !value.bytes().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-')
            })
        {
            return Err(ValidationError::new("Resource slug is invalid", "slug"));
        }
        Ok(Self(value))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The validated slug, unwrapped.
    #[must_use]
    pub fn into_string(self) -> String {
        self.0
    }
}

impl TryFrom<String> for ResourceSlug {
    type Error = ValidationError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::try_new(value)
    }
}

str_equality!(ResourceName);
str_equality!(ResourceSlug);
str_equality!(BundleDigest);
str_equality!(CanonicalRelativePath);

impl FromStr for ResourceSlug {
    type Err = ValidationError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::try_new(value)
    }
}

impl AsRef<str> for ResourceSlug {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for ResourceSlug {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// A validated, bounded set of user-facing tags.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub struct TagSet(Vec<String>);

impl TagSet {
    /// Validates and constructs a tag set while preserving input order.
    ///
    /// # Errors
    ///
    /// Returns an error when the set exceeds the tag or per-tag byte limits, or contains an
    /// empty or NUL-containing tag.
    pub fn try_new(values: Vec<String>) -> Result<Self, ValidationError> {
        if values.len() > 64
            || values
                .iter()
                .any(|value| value.trim().is_empty() || value.len() > 256 || value.contains('\0'))
        {
            return Err(ValidationError::new("Tag set is invalid", "tags"));
        }
        Ok(Self(values))
    }

    /// Normalizes authored tags (trimming whitespace and dropping blank entries) and validates
    /// the result.
    ///
    /// # Errors
    ///
    /// Returns an error under the same rules as [`Self::try_new`].
    pub fn normalized(values: Vec<String>) -> Result<Self, ValidationError> {
        Self::try_new(
            values
                .into_iter()
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
                .collect(),
        )
    }

    #[must_use]
    pub fn as_slice(&self) -> &[String] {
        &self.0
    }

    #[must_use]
    pub fn into_inner(self) -> Vec<String> {
        self.0
    }
}

impl<'de> Deserialize<'de> for TagSet {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let values = Vec::<String>::deserialize(deserializer)?;
        Self::try_new(values).map_err(serde::de::Error::custom)
    }
}

/// A tag as typed, in the form Kitling keeps tags: lowercase words joined by hyphens.
///
/// "Code Review" becomes "code-review". Anything but a letter or digit separates words. A
/// separator typed last stays as one hyphen, so the next word can follow it; [`tag_name`]
/// drops it.
#[must_use]
pub fn typed_tag(value: &str) -> String {
    let mut tag = String::with_capacity(value.len());
    let mut separated = false;
    for character in value.chars() {
        if character.is_alphanumeric() {
            if separated && !tag.is_empty() {
                tag.push('-');
            }
            separated = false;
            tag.extend(character.to_lowercase());
        } else {
            separated = true;
        }
    }
    if separated && !tag.is_empty() {
        tag.push('-');
    }
    tag
}

/// The tag `value` names once typed ([`typed_tag`] without a trailing hyphen); `None` when it
/// holds no letter or digit.
#[must_use]
pub fn tag_name(value: &str) -> Option<String> {
    let mut tag = typed_tag(value);
    if tag.ends_with('-') {
        tag.pop();
    }
    (!tag.is_empty()).then_some(tag)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resource::ResourceKind;

    #[test]
    fn authored_names_normalize_and_preserve_import_compatibility()
    -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(
            ResourceName::for_authoring("  Review  ")?.as_str(),
            "Review"
        );
        assert_eq!(ResourceName::for_authoring("你好")?.as_str(), "你好");
        assert!(ResourceName::try_new("R").is_ok());
        for name in [
            "",
            "  ",
            " R ",
            "界",
            "bad\0name",
            "Two\nlines",
            "Carriage\rreturn",
            "Tab\there",
            "Bell\u{7}",
            "Delete\u{7f}",
            "Next\u{85}line",
        ] {
            assert!(ResourceName::for_authoring(name).is_err(), "{name:?}");
        }
        // Surrounding whitespace, line breaks included, is trimmed before the check.
        assert_eq!(ResourceName::for_authoring("Review\n")?.as_str(), "Review");
        // Imported names keep the broader contract.
        assert!(ResourceName::try_new("Two\nlines").is_ok());
        assert!(ResourceName::for_authoring(&"x".repeat(512)).is_ok());
        assert!(ResourceName::for_authoring(&"x".repeat(513)).is_err());
        Ok(())
    }

    /// The 88-character name a tester typed is delivered under a 63-byte slug, cut where a word
    /// ends; the display name keeps every character.
    #[test]
    fn invocation_slugs_are_cut_at_a_word_within_64_bytes() -> Result<(), ValidationError> {
        let name = "Review pull requests for security regressions and summarize the risky changes, thank you";
        assert_eq!(name.len(), 88);
        assert_eq!(ResourceName::for_authoring(name)?.as_str(), name);
        assert_eq!(
            ResourceSlug::for_invocation(name, ResourceKind::Skill).as_str(),
            "review-pull-requests-for-security-regressions-and-summarize-the"
        );
        // A word ending exactly at the limit is kept whole.
        let exact = format!("{} {}", "a".repeat(31), "b".repeat(32));
        assert_eq!(
            ResourceSlug::for_invocation(&format!("{exact} more"), ResourceKind::Skill).as_str(),
            format!("{}-{}", "a".repeat(31), "b".repeat(32))
        );
        // One word longer than the limit is cut at the limit.
        assert_eq!(
            ResourceSlug::for_invocation(&"a".repeat(80), ResourceKind::Skill).as_str(),
            "a".repeat(64)
        );
        assert_eq!(
            ResourceSlug::for_invocation("  Review a PR!  ", ResourceKind::Skill).as_str(),
            "review-a-pr"
        );
        // A name without an ASCII letter or digit falls back to a hash, which the create dialog
        // refuses through `follows_name`.
        assert_eq!(
            ResourceSlug::for_invocation("你好", ResourceKind::Skill).as_str(),
            "resource-670d9743"
        );
        assert!(!ResourceSlug::follows_name("你好 — ✓"));
        assert!(ResourceSlug::follows_name("你好 2"));
        Ok(())
    }

    /// An identifier starts with a letter: a leading digit gets the kind as the first word.
    #[test]
    fn invocation_slugs_starting_with_a_digit_lead_with_the_kind() {
        assert_eq!(
            ResourceSlug::for_invocation("2FA helper", ResourceKind::Skill).as_str(),
            "skill-2fa-helper"
        );
        assert_eq!(
            ResourceSlug::for_invocation("1 Password", ResourceKind::Command).as_str(),
            "command-1-password"
        );
        let long = format!("2024 {}", "review ".repeat(20));
        let slug = ResourceSlug::for_invocation(&long, ResourceKind::Agent);
        assert!(slug.as_str().starts_with("agent-2024-review-"));
        assert!(slug.as_str().len() <= ResourceSlug::MAX_INVOCATION_BYTES);
        assert!(!slug.as_str().ends_with('-'));
    }

    /// Two long names differing only past the cut derive the same slug; the suffix that tells
    /// them apart cuts further so the identifier stays within 64 bytes.
    #[test]
    fn invocation_slugs_are_compared_after_the_cut() {
        let stem = "Review pull requests for security regressions and summarize the risky";
        let first_name = format!("{stem} changes now");
        let first = ResourceSlug::for_invocation(&first_name, ResourceKind::Skill);
        let second =
            ResourceSlug::for_invocation(&format!("{stem} commits later"), ResourceKind::Skill);
        assert_eq!(first, second);
        assert!(first.as_str().len() <= ResourceSlug::MAX_INVOCATION_BYTES);
        assert!(ResourceSlug::invocation_is_cut(
            &first_name,
            ResourceKind::Skill
        ));
        assert!(!ResourceSlug::invocation_is_cut(
            "Review",
            ResourceKind::Skill
        ));

        let full = ResourceSlug::new(&"a".repeat(64));
        assert_eq!(
            full.with_invocation_suffix(2).as_str(),
            format!("{}-2", "a".repeat(62))
        );
        assert_eq!(
            full.with_invocation_suffix(10).as_str().len(),
            ResourceSlug::MAX_INVOCATION_BYTES
        );
        let hyphen = ResourceSlug::new(&format!("{}-bc", "a".repeat(61)));
        assert_eq!(
            hyphen.with_invocation_suffix(2).as_str(),
            format!("{}-2", "a".repeat(61))
        );
    }

    /// An edit keeps a slug its name still makes, so an adopted `1password` folder or an older
    /// long slug stays put; a real rename derives the capped identifier.
    #[test]
    fn a_rename_derives_a_new_slug_only_when_the_name_makes_another() {
        let adopted = ResourceSlug::new("1password");
        assert_eq!(
            adopted.after_rename("1Password", ResourceKind::Skill),
            adopted
        );
        assert_eq!(
            adopted
                .after_rename("1Password manager", ResourceKind::Skill)
                .as_str(),
            "skill-1password-manager"
        );
        let name = "Review pull requests for security regressions and summarize the risky changes, thank you";
        let created = ResourceSlug::for_invocation(name, ResourceKind::Skill);
        assert_eq!(created.after_rename(name, ResourceKind::Skill), created);
        let older = crate::resource::slugify(name);
        assert_eq!(older.after_rename(name, ResourceKind::Skill), older);
    }

    #[test]
    fn canonical_relative_paths_reject_empty_dot_and_traversal_segments() {
        for valid in ["SKILL.md", "scripts/run.sh", "a/b/c.txt"] {
            assert!(CanonicalRelativePath::is_valid(valid), "{valid}");
        }
        for invalid in [
            "", "/abs", "a//b", "a/./b", "./a", "a/", "../a", "a/../b", "a\0b",
        ] {
            assert!(!CanonicalRelativePath::is_valid(invalid), "{invalid:?}");
        }
    }

    #[test]
    fn identifiers_debug_print_as_their_string_value() -> Result<(), ValidationError> {
        assert_eq!(
            format!("{:?}", ResourceId::try_new("resource-1")?),
            "\"resource-1\""
        );
        Ok(())
    }

    #[test]
    fn a_target_id_names_its_project_only_for_a_project_target() -> Result<(), ValidationError> {
        use crate::resource::Scope;
        let project = TargetId::for_harness("codex", Scope::Project, "project-1")?;
        assert_eq!(project.as_str(), "codex:project:project-1");
        assert_eq!(project.project_id(), Some("project-1"));
        let user = TargetId::for_harness("claude-code", Scope::User, "user")?;
        assert_eq!(user.as_str(), "claude-code:user:user");
        assert_eq!(user.project_id(), None);
        Ok(())
    }

    #[test]
    fn device_identifiers_share_the_bounded_semantic_id_contract()
    -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(DeviceId::try_new("device_1")?.as_str(), "device_1");
        assert!(DeviceId::try_new("unsafe/device").is_err());
        assert!(DeviceId::try_new("x".repeat(129)).is_err());
        Ok(())
    }

    #[test]
    fn a_typed_tag_becomes_lowercase_words_and_hyphens() {
        for (typed, as_typed, name) in [
            ("Code Review", "code-review", Some("code-review")),
            ("  code__review!! ", "code-review-", Some("code-review")),
            ("review ", "review-", Some("review")),
            ("-Écrit 2", "écrit-2", Some("écrit-2")),
            (" - ", "", None),
        ] {
            assert_eq!(typed_tag(typed), as_typed, "{typed:?}");
            assert_eq!(tag_name(typed).as_deref(), name, "{typed:?}");
        }
    }
}
