//! Open Harness identities.
//!
//! [`HarnessId`] names the five built-in Harnesses plus any other Harness by a validated
//! [`HarnessKey`]. The wire form is always the plain lowercase string used since the first
//! portable package (`"claude-code"`, `"codex"`, ...), so a package or sync payload written by a
//! newer client that knows more Harnesses still decodes on an older client: the unknown id
//! becomes [`HarnessId::Custom`] and serializes back unchanged.
//!
//! User-defined Harnesses use the reserved `custom:` namespace (for example
//! `custom:my-harness`) so they can never collide with a Harness a later Kitling ships.

use std::cell::Cell;
use std::collections::BTreeSet;
use std::fmt;
use std::sync::{Mutex, OnceLock, PoisonError};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::errors::ValidationError;

/// Longest accepted Harness key, in bytes.
pub const MAX_HARNESS_KEY_BYTES: usize = 64;
/// Most distinct non-built-in Harness keys one process will intern.
///
/// Keys are interned so [`HarnessId`] stays `Copy`; the bound keeps a hostile payload from
/// growing the interner without limit.
pub const MAX_INTERNED_HARNESS_KEYS: usize = 1024;
/// Namespace reserved for user-defined Harness specs.
pub const CUSTOM_HARNESS_PREFIX: &str = "custom:";

/// A validated, interned identity for a Harness that is not built in.
///
/// Keys are lowercase ASCII letters and digits separated by `-`, `_`, `.`, or `:`, start with a
/// letter or digit, and are at most [`MAX_HARNESS_KEY_BYTES`] long.
#[derive(Clone, Copy, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct HarnessKey(&'static str);

impl HarnessKey {
    /// Validates and interns a key.
    ///
    /// # Errors
    ///
    /// Returns a validation error for a malformed key or when the process interner is full.
    pub fn new(value: &str) -> Result<Self, ValidationError> {
        validate_key(value)?;
        intern(value).map(Self)
    }

    /// Returns the key's wire form.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        self.0
    }
}

impl fmt::Debug for HarnessKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.0, formatter)
    }
}

/// The identity of one native Harness.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum HarnessId {
    ClaudeCode,
    Codex,
    Cursor,
    OpenCode,
    DeepSeek,
    Pi,
    /// Gemini CLI: skills only.
    Gemini,
    /// GitHub Copilot (CLI and the VS Code agent): skills only.
    Copilot,
    /// Cline: skills only.
    Cline,
    /// Kiro: skills only.
    Kiro,
    /// Amp: skills only.
    Amp,
    /// A Harness this build does not ship: a user-defined spec or a newer client's built-in.
    Custom(HarnessKey),
}

impl HarnessId {
    /// Every built-in Harness in stable presentation order: the full ones, then the
    /// skills-only ones ([`Self::is_skills_only`]).
    pub const BUILT_IN: [Self; 11] = [
        Self::ClaudeCode,
        Self::Codex,
        Self::Cursor,
        Self::OpenCode,
        Self::DeepSeek,
        Self::Pi,
        Self::Gemini,
        Self::Copilot,
        Self::Cline,
        Self::Kiro,
        Self::Amp,
    ];

    /// Returns the stable wire value.
    #[must_use]
    pub const fn wire_value(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
            Self::Cursor => "cursor",
            Self::OpenCode => "opencode",
            Self::DeepSeek => "deepseek",
            Self::Pi => "pi",
            Self::Gemini => "gemini",
            Self::Copilot => "copilot",
            Self::Cline => "cline",
            Self::Kiro => "kiro",
            Self::Amp => "amp",
            Self::Custom(key) => key.as_str(),
        }
    }

    /// Returns the built-in Harness with a wire value, if any.
    #[must_use]
    pub fn built_in(value: &str) -> Option<Self> {
        Self::BUILT_IN
            .into_iter()
            .find(|harness| harness.wire_value() == value)
    }

    /// Parses any wire value: a built-in id, or a valid key for any other Harness.
    ///
    /// # Errors
    ///
    /// Returns a validation error when the value is not a valid Harness key.
    pub fn parse(value: &str) -> Result<Self, ValidationError> {
        Self::built_in(value).map_or_else(|| HarnessKey::new(value).map(Self::Custom), Ok)
    }

    /// Parses the id of a user-defined Harness spec, which must use the `custom:` namespace.
    ///
    /// # Errors
    ///
    /// Returns a validation error when the id is malformed or outside the `custom:` namespace.
    pub fn user_defined(value: &str) -> Result<Self, ValidationError> {
        if !value.starts_with(CUSTOM_HARNESS_PREFIX) || value.len() == CUSTOM_HARNESS_PREFIX.len() {
            return Err(ValidationError::new(
                format!("custom Harness ids must look like `{CUSTOM_HARNESS_PREFIX}<name>`"),
                "harness",
            ));
        }
        HarnessKey::new(value).map(Self::Custom)
    }

    /// Returns whether this build ships the Harness.
    #[must_use]
    pub const fn is_built_in(self) -> bool {
        !matches!(self, Self::Custom(_))
    }

    /// Returns whether this is a built-in that gets only Skills (its spec says
    /// `skills_only = true`). One detected on this Mac is never turned on by itself: it waits
    /// for the person to turn it on.
    #[must_use]
    pub const fn is_skills_only(self) -> bool {
        matches!(
            self,
            Self::Gemini | Self::Copilot | Self::Cline | Self::Kiro | Self::Amp
        )
    }
}

impl fmt::Display for HarnessId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.wire_value())
    }
}

impl Serialize for HarnessId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.wire_value())
    }
}

impl<'de> Deserialize<'de> for HarnessId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Self::parse(&value).map_err(|error| serde::de::Error::custom(error.message))
    }
}

fn validate_key(value: &str) -> Result<(), ValidationError> {
    let invalid = || {
        ValidationError::new(
            format!(
                "Harness ids are 1-{MAX_HARNESS_KEY_BYTES} lowercase letters, digits, or `-_.:`, starting with a letter or digit"
            ),
            "harness",
        )
    };
    let mut characters = value.chars();
    let valid_start = characters
        .next()
        .is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit());
    let valid_rest = characters.all(|character| {
        character.is_ascii_lowercase()
            || character.is_ascii_digit()
            || matches!(character, '-' | '_' | '.' | ':')
    });
    if valid_start && valid_rest && value.len() <= MAX_HARNESS_KEY_BYTES {
        Ok(())
    } else {
        Err(invalid())
    }
}

thread_local! {
    /// Whether this thread is decoding untrusted input, which may only name known keys.
    static LOOKUP_ONLY: Cell<bool> = const { Cell::new(false) };
}

/// Restores the previous lookup-only state, including when the decode panics.
struct LookupOnlyScope(bool);

impl Drop for LookupOnlyScope {
    fn drop(&mut self) {
        LOOKUP_ONLY.with(|lookup_only| lookup_only.set(self.0));
    }
}

/// Runs `decode` with Harness key interning disabled on this thread.
///
/// Inside it, [`HarnessId::parse`] (and so deserialization) accepts built-in ids and keys this
/// process already knows, such as its loaded Harness specs, but fails for any other key instead
/// of interning it. Decode untrusted wire input here so no client can exhaust the
/// [`MAX_INTERNED_HARNESS_KEYS`] interner the rest of the process relies on.
pub fn without_interning<T>(decode: impl FnOnce() -> T) -> T {
    let _scope = LookupOnlyScope(LOOKUP_ONLY.with(|lookup_only| lookup_only.replace(true)));
    decode()
}

fn intern(value: &str) -> Result<&'static str, ValidationError> {
    static INTERNED: OnceLock<Mutex<BTreeSet<&'static str>>> = OnceLock::new();
    let mut interned = INTERNED
        .get_or_init(|| Mutex::new(BTreeSet::new()))
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if let Some(existing) = interned.get(value) {
        return Ok(existing);
    }
    if LOOKUP_ONLY.with(Cell::get) {
        return Err(ValidationError::new(
            format!("unknown Harness id {value:?}"),
            "harness",
        ));
    }
    if interned.len() >= MAX_INTERNED_HARNESS_KEYS {
        return Err(ValidationError::new(
            "too many distinct Harness ids in one process",
            "harness",
        ));
    }
    let leaked: &'static str = Box::leak(value.to_owned().into_boxed_str());
    interned.insert(leaked);
    drop(interned);
    Ok(leaked)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_wire_values_round_trip_unchanged() -> Result<(), serde_json::Error> {
        for harness in HarnessId::BUILT_IN {
            let wire = serde_json::to_string(&harness)?;
            assert_eq!(wire, format!("\"{}\"", harness.wire_value()));
            assert_eq!(serde_json::from_str::<HarnessId>(&wire)?, harness);
        }
        assert_eq!(
            serde_json::from_str::<HarnessId>("\"claude-code\"")?,
            HarnessId::ClaudeCode
        );
        Ok(())
    }

    #[test]
    fn unknown_harness_ids_decode_as_custom_and_round_trip() -> Result<(), serde_json::Error> {
        let future: HarnessId = serde_json::from_str("\"windsurf\"")?;
        assert!(matches!(future, HarnessId::Custom(key) if key.as_str() == "windsurf"));
        assert_eq!(serde_json::to_string(&future)?, "\"windsurf\"");
        let custom: HarnessId = serde_json::from_str("\"custom:my-harness\"")?;
        assert_eq!(
            custom,
            HarnessId::user_defined("custom:my-harness")
                .map_err(|error| serde::de::Error::custom(error.message))?
        );
        Ok(())
    }

    #[test]
    fn malformed_harness_ids_are_rejected() {
        for value in ["", "Codex", "../etc", "has space", &"a".repeat(65)] {
            assert!(HarnessId::parse(value).is_err(), "{value:?}");
        }
        assert!(HarnessId::user_defined("my-harness").is_err());
        assert!(HarnessId::user_defined("custom:").is_err());
        assert!(HarnessId::user_defined("codex").is_err());
    }

    /// Untrusted input decoded without interning can name built-ins and already-known keys,
    /// but an unknown key fails instead of growing the process interner.
    #[test]
    fn decoding_without_interning_never_grows_the_interner() -> Result<(), ValidationError> {
        let unknown = "never-interned-by-any-other-test";
        assert!(without_interning(|| HarnessId::parse(unknown)).is_err());
        assert!(
            without_interning(|| serde_json::from_str::<HarnessId>(&format!("\"{unknown}\"")))
                .is_err()
        );
        assert_eq!(
            without_interning(|| HarnessId::parse("codex"))?,
            HarnessId::Codex
        );
        let known = HarnessId::user_defined("custom:known-before-decoding")?;
        assert_eq!(
            without_interning(|| HarnessId::parse("custom:known-before-decoding"))?,
            known
        );
        // Interning resumes outside the scope.
        assert!(HarnessId::parse("interned-after-the-scope").is_ok());
        Ok(())
    }

    /// The skills-only built-ins come last, and only they wait for Turn on.
    #[test]
    fn skills_only_built_ins_follow_the_full_ones() -> Result<(), ValidationError> {
        assert_eq!(HarnessId::parse("pi")?, HarnessId::Pi);
        assert_eq!(HarnessId::parse("gemini")?, HarnessId::Gemini);
        assert_eq!(HarnessId::parse("amp")?, HarnessId::Amp);
        let full = HarnessId::BUILT_IN
            .iter()
            .take_while(|harness| !harness.is_skills_only())
            .copied()
            .collect::<Vec<_>>();
        assert_eq!(full.last(), Some(&HarnessId::Pi));
        assert_eq!(full.len(), 6);
        assert!(
            HarnessId::BUILT_IN[full.len()..]
                .iter()
                .all(|harness| harness.is_skills_only())
        );
        assert!(!HarnessId::user_defined("custom:a")?.is_skills_only());
        Ok(())
    }

    #[test]
    fn built_ins_sort_before_custom_harnesses() -> Result<(), ValidationError> {
        let custom = HarnessId::user_defined("custom:a")?;
        let mut harnesses = vec![custom, HarnessId::DeepSeek, HarnessId::ClaudeCode];
        harnesses.sort();
        assert_eq!(
            harnesses,
            [HarnessId::ClaudeCode, HarnessId::DeepSeek, custom]
        );
        Ok(())
    }
}
