//! Marketplace catalogs: the plugins a catalog lists, where each one's files are, and what its
//! names claim.

use super::{
    CatalogError, MAX_DESCRIPTION_CHARS, MAX_NAME_CHARS, bounded, parse_json, relative_path, text,
};
use domain::harness::HarnessId;
use domain::trust::remote_text;
use domain::upstream::{
    DEFINITION_FIELDS, GitReference, MAX_DEFINITION_BYTES, PluginDefinition, ProposedSource,
    UpstreamName, UpstreamPath, github_url,
};
use engine::marketplace::{CatalogPlugin, MarketplaceCatalog, PluginSource, catalog_flags};
use serde_json::{Map, Value};
use std::collections::BTreeSet;

/// A marketplace catalog a repository may publish: its folder and file, relative to the
/// repository root, and the harness whose format it is in.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CatalogFile {
    pub folder: &'static str,
    pub file: &'static str,
    pub harness: HarnessId,
}

/// Every catalog a repository may publish, from the harness specs' `[plugins] catalog`, in
/// registry order: the first a repository holds is the one read.
#[must_use]
pub fn catalog_files() -> Vec<CatalogFile> {
    crate::spec::registry::HarnessRegistry::current()
        .harnesses()
        .filter_map(|harness| {
            let catalog = crate::spec::spec(harness)
                .plugins
                .as_ref()?
                .catalog
                .as_ref()?;
            Some(CatalogFile {
                folder: &catalog.folder,
                file: &catalog.file,
                harness,
            })
        })
        .collect()
}

pub const MAX_CATALOG_PLUGINS: usize = 1_000;

/// Parses the catalog `bytes` of the marketplace repository `identity` (host and
/// owner/repository, from its URL), flagging a name that claims what the repository is not.
///
/// It reads a catalog whose bare plugin names need a `metadata.pluginRoot`;
/// [`parse_catalog_for`] reads a harness's own format.
pub fn parse_catalog(bytes: &[u8], identity: &str) -> Result<MarketplaceCatalog, CatalogError> {
    parse_catalog_with(bytes, identity, BareNames::UnderPluginRoot)
}

/// Parses the catalog `bytes` in the format of `harness` ([`CatalogFile::harness`]).
///
/// It reads as [`parse_catalog`] does, except that a harness whose spec sets
/// `bare_names_at_root` (Cursor) also takes a bare plugin name as a folder of the repository
/// (under `metadata.pluginRoot` when it names one).
pub fn parse_catalog_for(
    bytes: &[u8],
    identity: &str,
    harness: HarnessId,
) -> Result<MarketplaceCatalog, CatalogError> {
    let at_root = crate::spec::spec(harness)
        .plugins
        .as_ref()
        .and_then(|plugins| plugins.catalog.as_ref())
        .is_some_and(|catalog| catalog.bare_names_at_root);
    let bare_names = if at_root {
        BareNames::AtRoot
    } else {
        BareNames::UnderPluginRoot
    };
    parse_catalog_with(bytes, identity, bare_names)
}

/// Where a catalog's bare plugin name is a folder.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum BareNames {
    /// Only under the catalog's `metadata.pluginRoot`.
    UnderPluginRoot,
    /// Under `metadata.pluginRoot`, or at the repository root when it names none.
    AtRoot,
}

fn parse_catalog_with(
    bytes: &[u8],
    identity: &str,
    bare_names: BareNames,
) -> Result<MarketplaceCatalog, CatalogError> {
    let value = parse_json(bytes)?;
    let plugins = value
        .get("plugins")
        .and_then(Value::as_array)
        .ok_or_else(|| CatalogError::Invalid("the catalog lists no plugins".into()))?;
    let plugin_root = value
        .pointer("/metadata/pluginRoot")
        .and_then(Value::as_str)
        .map(relative_path)
        .or_else(|| (bare_names == BareNames::AtRoot).then_some(Ok(None)));
    let raw_name = value
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let mut seen = BTreeSet::new();
    let mut unreadable = plugins.len().saturating_sub(MAX_CATALOG_PLUGINS);
    let mut entries = Vec::with_capacity(plugins.len().min(MAX_CATALOG_PLUGINS));
    for entry in plugins.iter().take(MAX_CATALOG_PLUGINS) {
        let Some(plugin) = entry
            .get("name")
            .and_then(Value::as_str)
            .and_then(|name| UpstreamName::parse(name).ok())
            .filter(|name| seen.insert(name.clone()))
        else {
            unreadable += 1;
            continue;
        };
        entries.push(catalog_plugin(
            entry,
            plugin,
            plugin_root.as_ref(),
            identity,
        ));
    }
    Ok(MarketplaceCatalog {
        name: text(value.get("name"), MAX_NAME_CHARS).unwrap_or_default(),
        plugins: entries,
        unreadable,
        flags: catalog_flags(raw_name, identity),
    })
}

fn catalog_plugin(
    entry: &Value,
    name: UpstreamName,
    plugin_root: Option<&Result<Option<UpstreamPath>, String>>,
    identity: &str,
) -> CatalogPlugin {
    let mut source = plugin_source(entry.get("source"), plugin_root);
    let display_name = text(entry.get("displayName"), MAX_NAME_CHARS)
        .or_else(|| text(entry.pointer("/interface/displayName"), MAX_NAME_CHARS));
    let source_identity = match &source {
        PluginSource::Repository(location) => location.url.identity(),
        _ => identity.to_owned(),
    };
    let mut flags = catalog_flags(name.as_str(), &source_identity);
    if let Some(raw) = entry
        .get("displayName")
        .or_else(|| entry.pointer("/interface/displayName"))
        .and_then(Value::as_str)
    {
        for flag in catalog_flags(raw, &source_identity) {
            if !flags.contains(&flag) {
                flags.push(flag);
            }
        }
    }
    let defines = entry.get("strict").and_then(Value::as_bool) == Some(false);
    let definition = defines
        .then(|| definition(entry))
        .flatten()
        .and_then(|raw| {
            PluginDefinition::parse(&raw)
                .map_err(|_| {
                    source = PluginSource::Refused(if raw.len() > MAX_DEFINITION_BYTES {
                        "the catalog entry is too large".into()
                    } else {
                        "the catalog entry's member fields are invalid".into()
                    });
                })
                .ok()
        });
    CatalogPlugin {
        display_name: display_name.unwrap_or_else(|| name.to_string()),
        description: text(entry.get("description"), MAX_DESCRIPTION_CHARS)
            .or_else(|| {
                text(
                    entry.pointer("/interface/shortDescription"),
                    MAX_DESCRIPTION_CHARS,
                )
            })
            .unwrap_or_default(),
        version: text(entry.get("version"), MAX_NAME_CHARS),
        category: text(entry.get("category"), MAX_NAME_CHARS),
        source,
        flags,
        definition,
        declares: if defines {
            super::plugin::declared_parts(entry)
        } else {
            Vec::new()
        },
        name,
    }
}

fn definition(entry: &Value) -> Option<String> {
    let mut fields = Map::new();
    for field in DEFINITION_FIELDS {
        let Some(value) = entry.get(field) else {
            continue;
        };
        let kept = match value {
            Value::Object(commands) if field == "commands" => Value::Object(
                commands
                    .iter()
                    .map(|(name, command)| {
                        let source = command.get("source").map_or_default(|source| {
                            Map::from_iter([("source".to_owned(), source.clone())])
                        });
                        (name.clone(), Value::Object(source))
                    })
                    .collect(),
            ),
            other => other.clone(),
        };
        fields.insert(field.to_owned(), kept);
    }
    (!fields.is_empty()).then(|| Value::Object(fields).to_string())
}

fn join(
    root: Option<&UpstreamPath>,
    path: Option<UpstreamPath>,
) -> Result<Option<UpstreamPath>, String> {
    match (root, path) {
        (None, path) => Ok(path),
        (Some(root), None) => Ok(Some(root.clone())),
        (Some(root), Some(path)) => UpstreamPath::parse(&format!("{root}/{path}"))
            .map(Some)
            .map_err(|error| remote_text(&error.message)),
    }
}

fn local_source(
    path: &str,
    plugin_root: Option<&Result<Option<UpstreamPath>, String>>,
) -> PluginSource {
    // A bare name resolves under `metadata.pluginRoot`; anything else must start with `./`.
    let bare = !path.contains('/') && path != "." && !path.starts_with("./");
    let resolved = if bare {
        match plugin_root {
            Some(Ok(root)) => relative_path(path).and_then(|path| join(root.as_ref(), path)),
            Some(Err(reason)) => Err(reason.clone()),
            None => Err(format!(
                "“{}” must start with ./",
                bounded(path, MAX_NAME_CHARS)
            )),
        }
    } else if path == "." || path.starts_with("./") {
        relative_path(path)
    } else {
        Err(format!(
            "“{}” must start with ./",
            bounded(path, MAX_NAME_CHARS)
        ))
    };
    resolved.map_or_else(PluginSource::Refused, PluginSource::Folder)
}

fn source_reference(source: &Value) -> Result<Option<GitReference>, String> {
    source
        .get("sha")
        .or_else(|| source.get("ref"))
        .and_then(Value::as_str)
        .map(|reference| {
            GitReference::parse(reference).map_err(|error| remote_text(&error.message))
        })
        .transpose()
}

fn repository_source(
    url: Result<String, String>,
    path: Option<&str>,
    source: &Value,
) -> PluginSource {
    let parsed = url.and_then(|url| {
        let reference = source_reference(source)?;
        let path = path.map(relative_path).transpose()?.flatten();
        let url = domain::upstream::SourceUrl::parse(&url)
            .map_err(|error| remote_text(&error.message))?;
        Ok(ProposedSource {
            url,
            reference,
            path,
        })
    });
    parsed.map_or_else(PluginSource::Refused, PluginSource::Repository)
}

fn is_root(path: &str) -> bool {
    matches!(path, "./" | ".")
}

fn plugin_source(
    value: Option<&Value>,
    plugin_root: Option<&Result<Option<UpstreamPath>, String>>,
) -> PluginSource {
    let Some(value) = value else {
        return PluginSource::Refused("no source".into());
    };
    if let Some(path) = value.as_str() {
        return local_source(path, plugin_root);
    }
    let field = |name: &str| value.get(name).and_then(Value::as_str);
    match field("source") {
        Some("local") => field("path").map_or_else(
            || PluginSource::Refused("no path".into()),
            |path| local_source(path, plugin_root),
        ),
        Some("github") => repository_source(
            field("repo").map_or_else(|| Err("no repository".into()), github_url),
            None,
            value,
        ),
        // The catalog's own repository root: the repository is the plugin (a bundle), never a
        // fetch of another repository.
        Some("url") if field("url").is_some_and(is_root) => PluginSource::Folder(None),
        Some("url") => repository_source(
            field("url")
                .map(str::to_owned)
                .ok_or_else(|| "no URL".into()),
            None,
            value,
        ),
        Some("git-subdir") => {
            let url = field("url").map_or_else(
                || Err("no URL".into()),
                |url| {
                    if url.contains("://") || url.contains('@') {
                        Ok(url.to_owned())
                    } else {
                        github_url(url)
                    }
                },
            );
            repository_source(url, field("path"), value)
        }
        Some("npm") => PluginSource::NotImported("npm package"),
        Some("pip") => PluginSource::NotImported("pip package"),
        Some("archive") => PluginSource::NotImported("zip download"),
        Some("command") => PluginSource::NotImported("command"),
        _ => PluginSource::NotImported("unknown source"),
    }
}
