//! Deterministic token-footprint estimation for rendered Target artifacts.

use domain::resource::ResourceKind;

use crate::target_application::TargetArtifactDraft;

/// Pinned local reference tokenizer identity.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct TokenizerProfile {
    /// Stable profile name.
    pub name: &'static str,
    /// Increment when the local algorithm changes.
    pub version: u32,
}

/// The deterministic tokenizer used for v1 estimates.
pub const REFERENCE_TOKENIZER: TokenizerProfile = TokenizerProfile {
    name: "comfy-reference",
    version: 1,
};

/// Version of the rendered-artifact contract used by the estimator.
pub const RENDERER_CONTRACT_VERSION: u32 = 1;

/// Token counts for one fully rendered Target artifact.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TokenFootprint {
    /// Tokens in the explicit primary/entrypoint file.
    pub instruction_tokens: u64,
    /// Tokens in other textual files in the rendered artifact.
    pub supporting_text_tokens: u64,
    /// Primary plus supporting textual tokens.
    pub full_bundle_tokens: u64,
    /// Number of binary/non-text files intentionally excluded.
    pub excluded_file_count: u32,
    /// Tokenizer identity used for this result.
    pub tokenizer: TokenizerProfile,
    /// Renderer contract identity used for this result.
    pub renderer_contract_version: u32,
}

/// What a harness loads every session for one rendered artifact (its idle cost).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ListingFootprint {
    /// Estimated tokens of the listing.
    pub listing_tokens: u64,
    /// Characters of the listing, for a harness's listing budget.
    pub listing_chars: u64,
}

/// Estimates the idle cost of one rendered artifact of `kind`.
///
/// An Instruction is always loaded, so its listing is its whole rendered primary file. A Skill,
/// Agent or Command is listed by its rendered name and description (`listing_text`, read by the
/// harness from the rendered primary file); without it the listing is unknown (`None`), never
/// zero. Counted with the same local estimate as per-use tokens.
#[must_use]
pub fn estimate_listing_footprint(
    kind: ResourceKind,
    primary_text: &str,
    listing_text: Option<&str>,
) -> Option<ListingFootprint> {
    let listing = match kind {
        ResourceKind::Instruction => primary_text,
        ResourceKind::Skill | ResourceKind::Agent | ResourceKind::Command => listing_text?,
    };
    Some(ListingFootprint {
        listing_tokens: count_text_tokens(listing),
        listing_chars: u64::try_from(listing.chars().count()).unwrap_or(u64::MAX),
    })
}

/// Why a rendered token footprint could not be calculated.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum TokenEstimateError {
    /// A Target artifact contained no files.
    #[error("rendered artifact has no files")]
    EmptyArtifact,
    /// The caller did not identify a primary rendered file.
    #[error("rendered artifact has no primary file")]
    EmptyPrimaryPath,
    /// The primary path did not match exactly one rendered file.
    #[error("primary file was not found: {0}")]
    PrimaryNotFound(String),
    /// The primary path matched more than one rendered file.
    #[error("primary file is ambiguous: {0}")]
    PrimaryAmbiguous(String),
    /// The primary file was not valid UTF-8 text.
    #[error("primary file is not UTF-8 text: {0}")]
    PrimaryNotText(String),
    /// A count exceeded the bounded integer representation.
    #[error("token count overflowed")]
    TokenCountOverflow,
}

/// Estimates the token footprint of a fully rendered artifact.
///
/// The draft owns Target-relative `primary_relative_path` because a directory artifact may
/// contain many files and the canonical Resource entrypoint is not necessarily the native
/// rendered entrypoint. The estimator counts textual supporting files as potential readable
/// context and excludes binary files. The result is a local reference estimate, not provider
/// billing or whole-conversation usage.
///
/// # Errors
///
/// Returns [`TokenEstimateError`] when the artifact is empty, the explicit primary file is not
/// uniquely present, the primary file is not text, or a bounded count overflows.
pub fn estimate_target_artifact_tokens(
    draft: &TargetArtifactDraft,
) -> Result<TokenFootprint, TokenEstimateError> {
    if draft.files.is_empty() {
        return Err(TokenEstimateError::EmptyArtifact);
    }
    if draft.primary_relative_path.is_empty() {
        return Err(TokenEstimateError::EmptyPrimaryPath);
    }
    let mut primary_files = draft
        .files
        .iter()
        .filter(|file| file.target_relative_path == draft.primary_relative_path);
    let primary = primary_files
        .next()
        .ok_or_else(|| TokenEstimateError::PrimaryNotFound(draft.primary_relative_path.clone()))?;
    if primary_files.next().is_some() {
        return Err(TokenEstimateError::PrimaryAmbiguous(
            draft.primary_relative_path.clone(),
        ));
    }
    let primary_text = std::str::from_utf8(&primary.content)
        .map_err(|_| TokenEstimateError::PrimaryNotText(draft.primary_relative_path.clone()))?;
    let instruction_tokens = count_text_tokens(primary_text);
    let mut supporting_text_tokens = 0_u64;
    let mut excluded_file_count = 0_u32;
    for file in &draft.files {
        if file.target_relative_path == draft.primary_relative_path {
            continue;
        }
        if let Some(text) = is_textual_media_type(&file.media_type)
            .then(|| std::str::from_utf8(&file.content).ok())
            .flatten()
        {
            supporting_text_tokens = supporting_text_tokens
                .checked_add(count_text_tokens(text))
                .ok_or(TokenEstimateError::TokenCountOverflow)?;
        } else {
            excluded_file_count = excluded_file_count
                .checked_add(1)
                .ok_or(TokenEstimateError::TokenCountOverflow)?;
        }
    }
    let full_bundle_tokens = instruction_tokens
        .checked_add(supporting_text_tokens)
        .ok_or(TokenEstimateError::TokenCountOverflow)?;
    Ok(TokenFootprint {
        instruction_tokens,
        supporting_text_tokens,
        full_bundle_tokens,
        excluded_file_count,
        tokenizer: REFERENCE_TOKENIZER,
        renderer_contract_version: RENDERER_CONTRACT_VERSION,
    })
}

fn is_textual_media_type(media_type: &str) -> bool {
    let lower = media_type.to_ascii_lowercase();
    lower.starts_with("text/")
        || lower.contains("json")
        || lower.contains("xml")
        || lower.contains("yaml")
        || lower.contains("toml")
        || lower.contains("markdown")
        || lower.contains("javascript")
}

fn count_text_tokens(text: &str) -> u64 {
    domain::tokens::approximate_tokens(text)
}

#[cfg(test)]
mod tests {
    use domain::resource::Compatibility;

    use super::*;

    #[test]
    fn primary_validation_preserves_error_precedence() {
        let mut draft = TargetArtifactDraft {
            root_path: "/tmp/root".into(),
            artifact_relative_path: "skill".into(),
            directory: true,
            compatibility: Compatibility::Exact,
            compatibility_note: "exact".into(),
            current_target_fingerprint: None,
            presence: crate::target_application::TargetPresence::Missing,
            representation: crate::target_application::TargetRepresentation::Planned,
            primary_relative_path: String::new(),
            files: Vec::new(),
        };
        assert_eq!(
            estimate_target_artifact_tokens(&draft),
            Err(TokenEstimateError::EmptyArtifact)
        );
        draft
            .files
            .push(crate::target_application::TargetArtifactDraftFile {
                relative_path: "SKILL.md".into(),
                target_relative_path: "SKILL.md".into(),
                content: vec![0xff],
                media_type: "text/markdown".into(),
                executable: false,
            });
        assert_eq!(
            estimate_target_artifact_tokens(&draft),
            Err(TokenEstimateError::EmptyPrimaryPath)
        );
        draft.primary_relative_path = "missing.md".into();
        assert_eq!(
            estimate_target_artifact_tokens(&draft),
            Err(TokenEstimateError::PrimaryNotFound("missing.md".into()))
        );
        draft.primary_relative_path = "SKILL.md".into();
        assert_eq!(
            estimate_target_artifact_tokens(&draft),
            Err(TokenEstimateError::PrimaryNotText("SKILL.md".into()))
        );
        draft.files.push(draft.files[0].clone());
        assert_eq!(
            estimate_target_artifact_tokens(&draft),
            Err(TokenEstimateError::PrimaryAmbiguous("SKILL.md".into()))
        );
    }

    #[test]
    fn the_listing_follows_the_description_and_never_the_body() {
        let listing = |description: &str, body: &str| {
            let text = format!("---\nname: review\ndescription: {description}\n---\n{body}");
            estimate_listing_footprint(
                ResourceKind::Skill,
                &text,
                Some(&format!("review\n{description}")),
            )
        };
        let short = listing("Reviews code.", "# Review");
        let long_description = listing(&"Reviews code carefully. ".repeat(20), "# Review");
        let long_body = listing("Reviews code.", &"Check every line. ".repeat(200));
        let (Some(short), Some(long_description), Some(long_body)) =
            (short, long_description, long_body)
        else {
            panic!("a skill with a description has a listing");
        };
        assert!(long_description.listing_tokens > short.listing_tokens);
        assert!(long_description.listing_chars > short.listing_chars);
        assert_eq!(
            long_body, short,
            "a longer body is per-use cost, not idle cost"
        );
        assert_eq!(
            estimate_listing_footprint(ResourceKind::Skill, "# Review", None),
            None,
            "an unreadable listing is unknown, not zero"
        );
    }

    #[test]
    fn an_instruction_listing_is_its_whole_file() {
        let text = "# Project rules\n\nAlways run the tests.";
        let listing = estimate_listing_footprint(ResourceKind::Instruction, text, None);
        assert_eq!(
            listing,
            Some(ListingFootprint {
                listing_tokens: count_text_tokens(text),
                listing_chars: u64::try_from(text.chars().count()).unwrap_or(u64::MAX),
            })
        );
    }

    #[test]
    fn token_estimate_uses_explicit_primary_and_skips_binary_files() {
        let draft = TargetArtifactDraft {
            root_path: "/tmp/root".into(),
            artifact_relative_path: "skill".into(),
            directory: true,
            compatibility: Compatibility::Exact,
            compatibility_note: "exact".into(),
            current_target_fingerprint: None,
            presence: crate::target_application::TargetPresence::Missing,
            representation: crate::target_application::TargetRepresentation::Planned,
            primary_relative_path: "native/README.md".into(),
            files: vec![
                crate::target_application::TargetArtifactDraftFile {
                    relative_path: "README.md".into(),
                    target_relative_path: "native/README.md".into(),
                    content: b"abcd ef".to_vec(),
                    executable: false,
                    media_type: "text/markdown".into(),
                },
                crate::target_application::TargetArtifactDraftFile {
                    relative_path: "native/README.md".into(),
                    target_relative_path: "config.json".into(),
                    content: b"{\"x\": true}".to_vec(),
                    executable: false,
                    media_type: "application/json".into(),
                },
                crate::target_application::TargetArtifactDraftFile {
                    relative_path: "image.png".into(),
                    target_relative_path: "image.png".into(),
                    content: vec![0, 159, 146, 150],
                    executable: false,
                    media_type: "image/png".into(),
                },
                crate::target_application::TargetArtifactDraftFile {
                    relative_path: ".DS_Store".into(),
                    target_relative_path: ".DS_Store".into(),
                    content: vec![0, 159, 146, 150],
                    executable: false,
                    media_type: "text/plain".into(),
                },
            ],
        };
        let footprint = estimate_target_artifact_tokens(&draft)
            .unwrap_or_else(|error| panic!("textual primary should estimate: {error}"));
        assert_eq!(footprint.instruction_tokens, 2);
        assert!(footprint.supporting_text_tokens > 0);
        assert_eq!(
            footprint.full_bundle_tokens,
            footprint.instruction_tokens + footprint.supporting_text_tokens
        );
        assert_eq!(footprint.excluded_file_count, 2);
    }
}
