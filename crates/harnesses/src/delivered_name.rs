//! The name Kitling delivers a Skill, Agent or Command under at a Target.
//!
//! The Library slug stays the Resource's identity (MCP URIs, editing, Discover); the delivered
//! name is computed from it, never stored. At a user Target an item of the user's own is
//! `<prefix>-<slug>` (Kitling's prefix, `kitling` unless the user changed it); a member of a
//! marketplace plugin is `<plugin>-<slug>`, so two skills named `review` load side by side in
//! every harness. Kitling's own plugin (Claude Code's skills-directory plugin) already carries
//! the prefix as its namespace (`/kitling:review`), so own items keep their slug there. At every
//! Project Target, the delivered name is the slug.
//!
//! Folders and frontmatter `name` both use it: several harnesses require the two to match.

use std::borrow::Cow;

use domain::{
    identifiers::ResourceSlug,
    installation::HarnessTarget,
    resource::{Resource, ResourceKind, Scope},
    skill_frontmatter::{
        frontmatter_field_present, set_frontmatter_field, split_skill_frontmatter, yaml_scalar,
    },
};

use crate::error::{HarnessError, Result};

/// The longest delivered name: harnesses refuse longer skill names, so Kitling refuses to deliver
/// under one rather than cut it.
pub const MAX_DELIVERED_NAME: usize = ResourceSlug::MAX_INVOCATION_BYTES;

/// The name `resource` is delivered under at `target`.
#[must_use]
pub fn delivered_name(resource: &Resource, target: &HarnessTarget) -> String {
    let slug = resource.slug.as_str();
    if resource.kind == ResourceKind::Instruction || target.scope == Scope::Project {
        return slug.to_owned();
    }
    if let Some(name) = engine::plugin_name::plugin_item_name(resource) {
        return name;
    }
    match target.install_roots.name_prefix.as_deref() {
        Some(prefix)
            if !crate::spec::spec(target.harness)
                .installs_into_plugin(target.scope, resource.kind) =>
        {
            engine::plugin_name::named(prefix, slug)
        }
        _ => slug.to_owned(),
    }
}

/// Whether `name` can be delivered: at most [`MAX_DELIVERED_NAME`] bytes.
#[must_use]
pub const fn fits(name: &str) -> bool {
    name.len() <= MAX_DELIVERED_NAME
}

/// `resource` as delivery writes it at `target`: under its delivered name.
///
/// Its frontmatter `name` is set to that name. Borrowed unchanged when the delivered name is
/// the slug, so a delivery without a prefix writes exactly what it always did.
///
/// # Errors
/// [`HarnessError::DeliveredNameTooLong`] when the delivered name is over
/// [`MAX_DELIVERED_NAME`] bytes.
pub fn as_delivered<'r>(
    resource: &'r Resource,
    target: &HarnessTarget,
) -> Result<Cow<'r, Resource>> {
    renamed(resource, delivered_name(resource, target))
}

/// `resource` named as a plugin item is delivered at every user Target (`<plugin>-<slug>`):
/// how a copy Kitling wrote for it reads, whatever the prefix. Borrowed for an item of the
/// user's own.
///
/// # Errors
/// As [`as_delivered`].
pub fn as_plugin_item(resource: &Resource) -> Result<Cow<'_, Resource>> {
    engine::plugin_name::plugin_item_name(resource)
        .map_or(Ok(Cow::Borrowed(resource)), |name| renamed(resource, name))
}

fn renamed(resource: &Resource, name: String) -> Result<Cow<'_, Resource>> {
    if name == resource.slug.as_str() {
        return Ok(Cow::Borrowed(resource));
    }
    if !fits(&name) {
        return Err(HarnessError::DeliveredNameTooLong { name });
    }
    let plugin = resource.plugin().map(ToOwned::to_owned);
    let mut fields = resource.clone().into_fields();
    if let Some((mut header, body)) = split_skill_frontmatter(&fields.entrypoint_content)
        && frontmatter_field_present(&header, "name:")
    {
        set_frontmatter_field(&mut header, "name", Some(&yaml_scalar(&name)));
        fields.entrypoint_content = format!("---\n{}\n---\n\n{}\n", header.join("\n"), body.trim());
    }
    fields.slug = ResourceSlug::try_from(name)?;
    Ok(Cow::Owned(
        Resource::try_from_fields(fields)?.with_plugin(plugin),
    ))
}

#[cfg(test)]
mod tests;
