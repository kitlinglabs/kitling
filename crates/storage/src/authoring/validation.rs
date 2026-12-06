//! Input validation for resource names, descriptions, tags, slugs, and identifiers.

use super::{AuthoringError, MAX_DESCRIPTION_BYTES};
use domain::{
    errors::ValidationError,
    identifiers::{CanonicalRelativePath, ResourceId, ResourceSlug},
    library::LibrarySnapshot,
    resource::{InvocationPolicy, ResourceKind, ResourceNameTaken},
};
use std::path::{Component, Path};

pub(super) fn ensure_unique_slug(
    snapshot: &LibrarySnapshot,
    slug: &ResourceSlug,
    kind: ResourceKind,
    except_id: Option<&ResourceId>,
) -> Result<(), AuthoringError> {
    ensure_unique_slug_except(snapshot, slug, kind, &[except_id])
}

pub(super) fn ensure_unique_slug_except(
    snapshot: &LibrarySnapshot,
    slug: &ResourceSlug,
    kind: ResourceKind,
    except: &[Option<&ResourceId>],
) -> Result<(), AuthoringError> {
    snapshot
        .resources
        .iter()
        .find(|resource| {
            &resource.slug == slug && resource.kind == kind && !except.contains(&Some(&resource.id))
        })
        .map_or(Ok(()), |existing| {
            Err(Box::new(ResourceNameTaken {
                id: existing.id.clone(),
                slug: existing.slug.clone(),
                kind,
            })
            .into())
        })
}

pub(super) fn free_invocation_slug(
    snapshot: &LibrarySnapshot,
    slug: ResourceSlug,
    name: &str,
    kind: ResourceKind,
    except: &[Option<&ResourceId>],
) -> Result<ResourceSlug, AuthoringError> {
    let refusal = match ensure_unique_slug_except(snapshot, &slug, kind, except) {
        Ok(()) => return Ok(slug),
        Err(refusal) => refusal,
    };
    if !ResourceSlug::invocation_is_cut(name, kind) {
        return Err(refusal);
    }
    (2..=u32::MAX)
        .map(|suffix| slug.with_invocation_suffix(suffix))
        .find(|candidate| ensure_unique_slug_except(snapshot, candidate, kind, except).is_ok())
        .ok_or(refusal)
}

pub(super) fn validate_name(value: &str) -> Result<String, AuthoringError> {
    Ok(domain::identifiers::ResourceName::for_authoring(value)?
        .as_str()
        .to_owned())
}

pub(super) fn validate_description(value: &str) -> Result<String, AuthoringError> {
    let value = value.trim();
    if value.len() > MAX_DESCRIPTION_BYTES {
        return Err(
            ValidationError::new("Description exceeds the size limit", "description").into(),
        );
    }
    Ok(value.to_owned())
}

pub(super) const INVOCABLE_DESCRIPTION_REQUIRED: &str =
    "A skill that loads on its own needs a description";

pub(super) fn ensure_invocable_description(
    kind: ResourceKind,
    invocation_policy: InvocationPolicy,
    description: &str,
) -> Result<(), AuthoringError> {
    if kind == ResourceKind::Skill
        && invocation_policy.allow_model_invocation
        && description.trim().is_empty()
    {
        return Err(ValidationError::new(INVOCABLE_DESCRIPTION_REQUIRED, "description").into());
    }
    Ok(())
}

pub(super) fn validate_content(content: &str) -> Result<(), AuthoringError> {
    if u64::try_from(content.len()).unwrap_or(u64::MAX) > crate::MAX_FILE_BYTES {
        Err(ValidationError::new("Content exceeds the size limit", "content").into())
    } else {
        Ok(())
    }
}

pub(super) fn validate_generated(value: &str, field: &str) -> Result<String, AuthoringError> {
    if value.is_empty() || value.len() > 512 || value.contains('\0') {
        Err(ValidationError::new("Generated value is invalid", field).into())
    } else {
        Ok(value.to_owned())
    }
}

pub(super) fn validate_resource_id(value: &str) -> Result<ResourceId, AuthoringError> {
    ResourceId::try_new(value.to_owned())
        .map_err(|_| ValidationError::new("Resource id is not a safe path component", "id").into())
}

pub(super) fn validate_capsule_id(value: &str) -> Result<(), AuthoringError> {
    if value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err(AuthoringError::RecoveryRequired(format!(
            "unsafe capsule id {value:?}"
        )))
    }
}

pub(super) fn validate_internal_name(value: &str) -> Result<(), AuthoringError> {
    let mut components = Path::new(value).components();
    if value.contains('\0')
        || !matches!(components.next(), Some(Component::Normal(_)))
        || components.next().is_some()
    {
        Err(AuthoringError::RecoveryRequired(format!(
            "unsafe transaction file name {value:?}"
        )))
    } else {
        Ok(())
    }
}

pub(super) fn validate_relative_path(value: &str) -> Result<(), AuthoringError> {
    CanonicalRelativePath::try_new(value.to_owned())
        .map(|_| ())
        .map_err(Into::into)
}
