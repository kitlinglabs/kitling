//! The longer names items from elsewhere take: a marketplace plugin's item is delivered under its
//! plugin's name, and an upstream item whose own name is taken is installed under its source's.

use domain::identifiers::ResourceSlug;
use domain::upstream::{SourceUrl, UpstreamSourceKind};

pub const MAX_PLUGIN_NAME: usize = 40;

/// Whether `name` can start a delivered name.
///
/// A lowercase ASCII letter, then lowercase letters, digits, or single `-` between them, at most
/// [`MAX_PLUGIN_NAME`] characters. It becomes part of a folder name (`moonpay-review`).
#[must_use]
pub fn valid_plugin_name(name: &str) -> bool {
    name.len() <= MAX_PLUGIN_NAME
        && name.starts_with(|character: char| character.is_ascii_lowercase())
        && !name.ends_with('-')
        && !name.contains("--")
        && name.chars().all(|character| {
            character.is_ascii_lowercase() || character.is_ascii_digit() || character == '-'
        })
}

/// `<namespace>-<slug>`, or the slug alone when it already carries the namespace (plugin
/// `deploy`'s skill `deploy` stays `deploy`, and one installed as `moonpay-review` because
/// `review` was taken stays that).
#[must_use]
pub fn named(namespace: &str, slug: &str) -> String {
    let carries_it = slug
        .strip_prefix(namespace)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('-'));
    if carries_it {
        slug.to_owned()
    } else {
        format!("{namespace}-{slug}")
    }
}

/// A plugin member's delivered name at every user Target: `<plugin>-<slug>`.
///
/// `None` for an item of the user's own, or a plugin whose name is not a plain name.
#[must_use]
pub fn plugin_item_name(resource: &domain::resource::Resource) -> Option<String> {
    member_name(resource.plugin(), resource.slug.as_str())
}

/// [`plugin_item_name`] from the member's `plugin` and `slug` alone, as a list row has them.
#[must_use]
pub fn member_name(plugin: Option<&str>, slug: &str) -> Option<String> {
    plugin
        .filter(|plugin| valid_plugin_name(plugin))
        .map(|plugin| named(plugin, slug))
}

/// Every slug an item delivered as `name` can have: `name` itself, or what follows a plugin's name
/// in it ([`member_name`]).
pub fn slugs_delivered_as(name: &str) -> impl Iterator<Item = &str> {
    std::iter::once(name).chain(name.match_indices('-').map(|(dash, _)| &name[dash + 1..]))
}

/// What a search types when it names an item as harnesses do (`plugin-dev-agent-creator`,
/// `/plugin-dev:agent-creator`, `$deploy`), spelled as [`member_name`] spells it.
///
/// `None` for a search of several words, which is never a name.
#[must_use]
pub fn searched_name(query: &str) -> Option<String> {
    let name = query.trim().trim_start_matches(['/', '$']);
    (!name.is_empty() && !name.contains(char::is_whitespace))
        .then(|| name.to_lowercase().replace(':', "-"))
}

/// Whether a copy named `name` can be Kitling's delivery of `resource`: its slug, or its plugin
/// item name.
#[must_use]
pub fn answers_to(resource: &domain::resource::Resource, name: &str) -> bool {
    resource.slug.as_str() == name || plugin_item_name(resource).is_some_and(|named| named == name)
}

/// The name an item `slug` from `source` takes when `slug` is taken: `<repo>-<slug>`.
///
/// The owner names a repository that is the item itself (`acme/review`'s `review` is
/// `acme-review`), and the plugin a marketplace plugin's item.
///
/// `repository` is where a Kitling pick's files came from, which its source doesn't say.
/// `None` when there is no repository, or when that is no name harnesses accept, so the person
/// is asked for one.
#[must_use]
pub fn longer_slug(
    source: &UpstreamSourceKind,
    repository: Option<&SourceUrl>,
    slug: &ResourceSlug,
) -> Option<ResourceSlug> {
    let namespace = match source {
        UpstreamSourceKind::Marketplace { plugin, .. } => plugin.to_string(),
        UpstreamSourceKind::KitlingCatalog { .. } => repository_name(repository?, slug),
        UpstreamSourceKind::Git { url, .. } => repository_name(url, slug),
    };
    let namespace = domain::resource::slugify(&namespace);
    let longer = named(namespace.as_str(), slug.as_str());
    (longer != slug.as_str() && longer.len() <= ResourceSlug::MAX_INVOCATION_BYTES)
        .then(|| ResourceSlug::try_new(longer).ok())
        .flatten()
}

fn repository_name(url: &SourceUrl, slug: &ResourceSlug) -> String {
    let identity = url.identity();
    let mut parts = identity
        .trim_end_matches('/')
        .rsplit('/')
        .map(|part| part.trim_end_matches(".git"));
    let repository = parts.next().unwrap_or_default();
    if domain::resource::slugify(repository) == *slug {
        parts.next().unwrap_or(repository).to_owned()
    } else {
        repository.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use domain::upstream::{ProposedSource, UpstreamName};

    #[test]
    fn the_slugs_of_a_delivered_name_include_every_member_it_can_be() {
        for (plugin, slug) in [
            (None, "agent-creator"),
            (Some("moonpay"), "review"),
            (Some("plugin-dev"), "agent-creator"),
            (Some("deploy"), "deploy"),
        ] {
            let name = member_name(plugin, slug).unwrap_or_else(|| slug.to_owned());
            assert!(
                slugs_delivered_as(&name).any(|found| found == slug),
                "{plugin:?} {slug}"
            );
        }
        assert_eq!(
            slugs_delivered_as("plugin-dev-creator").collect::<Vec<_>>(),
            ["plugin-dev-creator", "dev-creator", "creator"]
        );
    }

    #[test]
    fn a_taken_name_takes_its_sources() -> Result<(), Box<dyn std::error::Error>> {
        let source = |url: &str| -> Result<ProposedSource, Box<dyn std::error::Error>> {
            Ok(ProposedSource {
                url: SourceUrl::parse(url)?,
                reference: None,
                path: None,
            })
        };
        let git = |url: &str| -> Result<UpstreamSourceKind, Box<dyn std::error::Error>> {
            Ok(UpstreamSourceKind::Git {
                url: SourceUrl::parse(url)?,
                reference: None,
                path: None,
            })
        };
        let plugin = UpstreamSourceKind::Marketplace {
            catalog: source("https://github.com/moonpay/skills")?,
            plugin: UpstreamName::parse("moonpay")?,
            location: source("https://github.com/moonpay/skills")?,
            definition: None,
        };
        let review = ResourceSlug::try_new("review")?;
        for (kind, name) in [
            (git("https://github.com/acme/review")?, "acme-review"),
            (git("https://github.com/acme/skills")?, "skills-review"),
            (plugin, "moonpay-review"),
        ] {
            assert_eq!(
                longer_slug(&kind, None, &review)
                    .as_ref()
                    .map(ResourceSlug::as_str),
                Some(name),
                "{kind:?}"
            );
        }
        let pick = UpstreamSourceKind::KitlingCatalog {
            entry: UpstreamName::parse("review")?,
        };
        let named = |repository: Option<&SourceUrl>| {
            longer_slug(&pick, repository, &review).map(|slug| slug.to_string())
        };
        let skills = SourceUrl::parse("https://github.com/acme/skills")?;
        assert_eq!(named(Some(&skills)).as_deref(), Some("skills-review"));
        assert_eq!(named(None), None, "never a made-up name");
        let long = ResourceSlug::try_new("a".repeat(62))?;
        assert_eq!(
            longer_slug(&git("https://github.com/acme/skills")?, None, &long),
            None,
            "too long for harnesses, so the person names it"
        );
        Ok(())
    }

    #[test]
    fn a_name_already_carrying_its_plugin_is_not_doubled() {
        assert_eq!(named("moonpay", "review"), "moonpay-review");
        assert_eq!(named("moonpay", "moonpay-review"), "moonpay-review");
        assert_eq!(named("deploy", "deploy"), "deploy");
        assert_eq!(named("deploy", "deployment"), "deploy-deployment");
    }

    #[test]
    fn plugin_names_are_plain_lowercase() {
        for name in ["moonpay", "acme-tools", "a1", "k"] {
            assert!(valid_plugin_name(name), "{name}");
        }
        for name in [
            "", "MoonPay", "1team", "-team", "team-", "team--x", "team.x", "../x", "é",
        ] {
            assert!(!valid_plugin_name(name), "{name}");
        }
        assert!(!valid_plugin_name(&"a".repeat(MAX_PLUGIN_NAME + 1)));
    }
}
