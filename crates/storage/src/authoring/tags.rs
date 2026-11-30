//! Tagging Resources (docs/library-control-plan.md, Phase 3): one change to the Library's tags,
//! published as one authority commit in which each Resource it changes gets a new revision.
//! Tags are not part of what a harness reads, so no canonical bundle is written and no copy
//! goes out of date.

use super::bundle_transaction::commit_metadata;
use super::write_session::load_for_write;
use super::{AuthoringError, Clock, IdGenerator, LibraryWriteSession, ResourceAuthoring};
use crate::library_store::RevisionOrigins;
use domain::{
    errors::{NotFoundError, ValidationError},
    identifiers::{ResourceId, TagSet, tag_name},
    revision::RevisionOrigin,
};
use engine::mutations::TagChange;
use std::collections::HashSet;
use std::path::Path;

impl<I, C> ResourceAuthoring<I, C>
where
    I: IdGenerator,
    C: Clock,
{
    /// Applies `change` to each Resource's current tags, recording `revision_origin` on every
    /// new revision; returns the Resources it changed, in Library order. A Resource already as
    /// the change asks is left alone, and a change that alters none commits nothing.
    ///
    /// # Errors
    ///
    /// Returns a validation error for a tag with no letter or digit, a not-found error when a
    /// listed Resource is not in the Library, or another typed authoring failure.
    pub fn change_tags(
        &self,
        data_root: &Path,
        change: &TagChange,
        revision_origin: RevisionOrigin,
    ) -> Result<Vec<ResourceId>, AuthoringError> {
        let retag = Retag::of(change)?;
        let mut session = LibraryWriteSession::acquire(data_root)?;
        let mut snapshot = load_for_write(&mut session, false)?;
        if let Some(listed) = &retag.only
            && let Some(missing) = listed.iter().find(|id| {
                !snapshot
                    .resources
                    .iter()
                    .any(|resource| &resource.id == *id)
            })
        {
            return Err(
                NotFoundError::new("Resource was not found", "Resource", missing.clone()).into(),
            );
        }
        let updated_at = super::validate_generated(&self.clock.now(), "clock")?;
        let mut changed = Vec::new();
        for index in 0..snapshot.resources.len() {
            let current = &snapshot.resources[index];
            if retag
                .only
                .as_ref()
                .is_some_and(|only| !only.contains(&current.id))
            {
                continue;
            }
            let Some(tags) = retag.apply(&current.tags) else {
                continue;
            };
            let mut fields = current.clone().into_fields();
            fields.tags = TagSet::try_new(tags)?.into_inner();
            fields.updated_at.clone_from(&updated_at);
            let transition = current.transition_fields(fields)?;
            changed.push(current.id.clone());
            super::apply_resource_transition(&mut snapshot, index, transition)?;
        }
        if !changed.is_empty() {
            commit_metadata(
                &mut session,
                &snapshot,
                &RevisionOrigins::every(revision_origin),
            )?;
        }
        Ok(changed)
    }
}

/// A [`TagChange`] ready to apply: the tag it removes, the tag it adds, and the Resources it is
/// limited to (every Resource carrying `remove` for a rename or a delete).
struct Retag {
    remove: Option<String>,
    add: Option<String>,
    only: Option<HashSet<ResourceId>>,
}

impl Retag {
    fn of(change: &TagChange) -> Result<Self, AuthoringError> {
        let typed = |tag: &str| {
            tag_name(tag).ok_or_else(|| {
                AuthoringError::from(ValidationError::new("A tag needs a letter or digit", "tag"))
            })
        };
        Ok(match change {
            TagChange::Add { tag, resource_ids } => Self {
                remove: None,
                add: Some(typed(tag)?),
                only: Some(resource_ids.iter().cloned().collect()),
            },
            TagChange::Remove { tag, resource_ids } => Self {
                remove: Some(tag.clone()),
                add: None,
                only: Some(resource_ids.iter().cloned().collect()),
            },
            TagChange::Rename { tag, to } => Self {
                remove: Some(tag.clone()),
                add: Some(typed(to)?),
                only: None,
            },
            TagChange::Delete { tag } => Self {
                remove: Some(tag.clone()),
                add: None,
                only: None,
            },
        })
    }

    /// `tags` after this change, or `None` when it leaves them as they are. A rename or a
    /// delete touches only a Resource carrying the tag; a renamed tag keeps its place, and one
    /// the Resource already carries under the new name is kept once.
    fn apply(&self, tags: &[String]) -> Option<Vec<String>> {
        if self.remove.is_some() && self.remove == self.add {
            return None;
        }
        let carries = |tag: &str| tags.iter().any(|carried| carried == tag);
        let removes = self.remove.as_deref().filter(|tag| carries(tag));
        if self.only.is_none() && removes.is_none() {
            return None;
        }
        let adds = self.add.as_deref().filter(|tag| !carries(tag));
        if removes.is_none() && adds.is_none() {
            return None;
        }
        let mut next = Vec::with_capacity(tags.len() + 1);
        for tag in tags {
            if Some(tag.as_str()) == removes {
                if let Some(added) = adds.filter(|_| self.only.is_none()) {
                    next.push(added.to_owned());
                }
            } else {
                next.push(tag.clone());
            }
        }
        if let Some(added) = adds
            && !next.iter().any(|tag| tag == added)
        {
            next.push(added.to_owned());
        }
        Some(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tags(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn a_change_applies_to_one_resources_tags() -> Result<(), AuthoringError> {
        let id = ResourceId::try_new("resource-1").map_err(AuthoringError::Validation)?;
        let add = Retag::of(&TagChange::Add {
            tag: "Code Review".into(),
            resource_ids: vec![id.clone()],
        })?;
        assert_eq!(add.apply(&tags(&["a"])), Some(tags(&["a", "code-review"])));
        assert_eq!(add.apply(&tags(&["code-review"])), None);
        let remove = Retag::of(&TagChange::Remove {
            tag: "a".into(),
            resource_ids: vec![id],
        })?;
        assert_eq!(remove.apply(&tags(&["a", "b"])), Some(tags(&["b"])));
        assert_eq!(remove.apply(&tags(&["b"])), None);
        let rename = Retag::of(&TagChange::Rename {
            tag: "a".into(),
            to: "C".into(),
        })?;
        assert_eq!(rename.apply(&tags(&["a", "b"])), Some(tags(&["c", "b"])));
        assert_eq!(rename.apply(&tags(&["a", "c"])), Some(tags(&["c"])));
        assert_eq!(rename.apply(&tags(&["b"])), None);
        let delete = Retag::of(&TagChange::Delete { tag: "a".into() })?;
        assert_eq!(delete.apply(&tags(&["b", "a"])), Some(tags(&["b"])));
        assert_eq!(delete.apply(&tags(&["b"])), None);
        assert!(matches!(
            Retag::of(&TagChange::Rename {
                tag: "a".into(),
                to: " - ".into(),
            }),
            Err(AuthoringError::Validation(_))
        ));
        Ok(())
    }
}
