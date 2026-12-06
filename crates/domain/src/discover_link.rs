//! Discover links: `kitling://discover/<owner>/<repository>[/<skill>]` URLs that open, in the
//! Kitling app, a directory entry's page in Discover.
//!
//! The path is the one kitling.ai/skills uses for the same page, so the website links to the app
//! by changing only the start. Anyone can write a link, so opening one never installs anything:
//! the app shows the entry's page and the user installs from there.

use crate::approval_link::SCHEME;

const HOST: &str = "discover";
const MAX_SEGMENT_LEN: usize = 100;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiscoverLink {
    owner: String,
    repository: String,
    skill: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum DiscoverLinkError {
    #[error("not a kitling:// link")]
    NotKitling,
    #[error("not a kitling://discover/ link")]
    NotDiscover,
    #[error("the discover link's path is malformed")]
    Malformed,
}

impl DiscoverLink {
    pub fn new(
        owner: &str,
        repository: &str,
        skill: Option<&str>,
    ) -> Result<Self, DiscoverLinkError> {
        let plain = [Some(owner), Some(repository), skill]
            .into_iter()
            .flatten()
            .all(is_plain_segment);
        if !plain {
            return Err(DiscoverLinkError::Malformed);
        }
        Ok(Self {
            owner: owner.to_owned(),
            repository: repository.to_owned(),
            skill: skill.map(str::to_owned),
        })
    }

    #[must_use]
    pub fn owner(&self) -> &str {
        &self.owner
    }

    #[must_use]
    pub fn repository(&self) -> &str {
        &self.repository
    }

    #[must_use]
    pub fn skill(&self) -> Option<&str> {
        self.skill.as_deref()
    }

    #[must_use]
    pub fn url(&self) -> String {
        let repository = format!("{SCHEME}://{HOST}/{}/{}", self.owner, self.repository);
        self.skill.as_ref().map_or_else(
            || repository.clone(),
            |skill| format!("{repository}/{skill}"),
        )
    }

    /// Reads a link. Only the scheme is case-insensitive; names keep their case for display and
    /// are matched against the directory without it. Nothing is percent-decoded, and a query, a
    /// fragment, an empty segment, or a fourth segment is refused rather than ignored.
    pub fn parse(url: &str) -> Result<Self, DiscoverLinkError> {
        let rest = url
            .split_once("://")
            .filter(|(scheme, _)| scheme.eq_ignore_ascii_case(SCHEME))
            .map(|(_, rest)| rest)
            .ok_or(DiscoverLinkError::NotKitling)?;
        let path = rest
            .strip_prefix(HOST)
            .and_then(|rest| rest.strip_prefix('/'))
            .ok_or(DiscoverLinkError::NotDiscover)?;
        let segments: Vec<&str> = path.split('/').collect();
        match segments.as_slice() {
            [owner, repository] => Self::new(owner, repository, None),
            [owner, repository, skill] => Self::new(owner, repository, Some(skill)),
            _ => Err(DiscoverLinkError::Malformed),
        }
    }
}

/// A name as GitHub and the directory spell it: ASCII letters, digits, `-`, `_`, and `.`, but
/// never a path step (`.` or `..`). No `/`, `%`, `?`, `#`, or space can follow.
fn is_plain_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment.len() <= MAX_SEGMENT_LEN
        && segment != "."
        && segment != ".."
        && segment
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

#[cfg(test)]
#[path = "discover_link_tests.rs"]
mod tests;
