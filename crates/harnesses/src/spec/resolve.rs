//! Template expansion and root resolution for [`HarnessSpec`](super::HarnessSpec) data.

use std::path::{Path, PathBuf};

use super::RootSpec;

pub const PARENT: &str = "{parent}";

const PLACEHOLDERS: [&str; 7] = [
    "slug",
    "slug_snake",
    "name",
    "description",
    "instructions",
    "content",
    "allow_model_invocation",
];

/// A layout or field template that cannot be expanded.
#[derive(Debug, thiserror::Error)]
pub enum TemplateError {
    #[error("unbalanced `}}`")]
    UnbalancedClose,
    #[error("unclosed `{{`")]
    Unclosed,
    #[error("unknown placeholder {{{0}}}")]
    UnknownPlaceholder(String),
}

fn segments(template: &str) -> Result<Vec<(bool, &str)>, TemplateError> {
    let mut segments = Vec::new();
    let mut rest = template;
    while let Some(open) = rest.find(['{', '}']) {
        if rest[open..].starts_with('}') {
            return Err(TemplateError::UnbalancedClose);
        }
        let Some(close) = rest[open..].find('}').map(|offset| open + offset) else {
            return Err(TemplateError::Unclosed);
        };
        if open > 0 {
            segments.push((false, &rest[..open]));
        }
        segments.push((true, &rest[open + 1..close]));
        rest = &rest[close + 1..];
    }
    if !rest.is_empty() {
        segments.push((false, rest));
    }
    Ok(segments)
}

pub fn validate_template(template: &str) -> Result<(), TemplateError> {
    for (placeholder, name) in segments(template)? {
        if placeholder && !PLACEHOLDERS.contains(&name) {
            return Err(TemplateError::UnknownPlaceholder(name.to_owned()));
        }
    }
    Ok(())
}

/// Expands a validated template in a single pass, so substituted text is never re-expanded.
pub fn expand(template: &str, value: &dyn Fn(&str) -> String) -> String {
    let Ok(segments) = segments(template) else {
        return template.to_owned();
    };
    segments
        .into_iter()
        .map(|(placeholder, text)| {
            if placeholder {
                value(text)
            } else {
                text.to_owned()
            }
        })
        .collect()
}

/// Whether `name` is a headless placeholder's name: a lowercase identifier, so literal JSON such
/// as `{"sandbox":true}` or `mcp_servers={}` never reads as one.
pub fn is_placeholder_name(name: &str) -> bool {
    let mut characters = name.chars();
    characters
        .next()
        .is_some_and(|first| first.is_ascii_lowercase() || first == '_')
        && characters.all(|character| {
            character.is_ascii_lowercase() || character.is_ascii_digit() || character == '_'
        })
}

/// Fills `argument`'s `{name}` placeholders in a single pass, so a filled value that itself holds
/// `{model}` or any other placeholder is never filled again. Every other brace stays as written.
/// `None` when a placeholder has no value.
pub fn fill_placeholders<'v>(
    argument: &str,
    value: &dyn Fn(&str) -> Option<&'v str>,
) -> Option<String> {
    let mut filled = String::with_capacity(argument.len());
    let mut rest = argument;
    while let Some(open) = rest.find('{') {
        filled.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        match after.split_once('}') {
            Some((name, tail)) if is_placeholder_name(name) => {
                filled.push_str(value(name)?);
                rest = tail;
            }
            _ => {
                filled.push('{');
                rest = after;
            }
        }
    }
    filled.push_str(rest);
    Some(filled)
}

impl super::HeadlessSpec {
    /// The harness's arguments for one trial, in order, each placeholder filled once by `value`
    /// ([`fill_placeholders`]). A group of arguments is passed whole or not at all: `--model`
    /// without its value never.
    #[must_use]
    pub fn trial_arguments<'v>(&self, value: &dyn Fn(&str) -> Option<&'v str>) -> Vec<String> {
        [
            &self.args,
            &self.sandbox,
            &self.model_args,
            &self.effort_args,
            &self.workspace_args,
            &self.delivery_args,
            &self.budget_args,
            &self.turn_args,
            &self.subcommand,
        ]
        .into_iter()
        .flat_map(|group| filled_group(group, value))
        .collect()
    }

    /// Whether this harness can answer structured helper questions (drafting and judging).
    #[must_use]
    pub const fn supports_helper(&self) -> bool {
        !self.helper_args.is_empty()
    }

    /// The arguments of a helper question on `model` whose answer follows `schema` (or
    /// `schema_file`), optionally with `effort` ([`Self::helper_args`]); empty when the harness
    /// answers none.
    #[must_use]
    pub fn helper_arguments(
        &self,
        model: &str,
        schema: &str,
        schema_file: &str,
        effort: Option<&str>,
    ) -> Vec<String> {
        let mut args = filled_group(&self.helper_args, &|name| match name {
            "model" => Some(model),
            "schema" => Some(schema),
            "schema_file" => Some(schema_file),
            _ => None,
        });
        if !args.is_empty()
            && let Some(effort) = effort
        {
            args.extend(filled_group(&self.effort_args, &|name| match name {
                "effort" => Some(effort),
                _ => None,
            }));
        }
        args
    }
}

fn filled_group<'v>(group: &[String], value: &dyn Fn(&str) -> Option<&'v str>) -> Vec<String> {
    group
        .iter()
        .map(|argument| fill_placeholders(argument, value))
        .collect::<Option<Vec<String>>>()
        .unwrap_or_default()
}

pub type EnvLookup<'a> = &'a dyn Fn(&str) -> Option<PathBuf>;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResolvedRoot {
    pub path: PathBuf,
    pub from_env: Option<String>,
}

/// Resolves a named root: a non-empty `env` override wins, then the first resolvable candidate.
///
/// `lookup` is `None` when resolving a fixed home without consulting the process environment,
/// in which case only `~` candidates apply.
pub fn resolve_root(
    root: &RootSpec,
    home: Option<&Path>,
    lookup: Option<EnvLookup<'_>>,
) -> Option<ResolvedRoot> {
    if let (Some(lookup), Some(variable)) = (lookup, root.env.as_deref())
        && let Some(path) = lookup(variable)
    {
        return Some(ResolvedRoot {
            path,
            from_env: Some(variable.to_owned()),
        });
    }
    let join = |base: PathBuf, relative: &str| {
        if relative.is_empty() {
            base
        } else {
            base.join(relative)
        }
    };
    root.default.iter().find_map(|candidate| {
        if let Some(rest) = candidate.strip_prefix('~') {
            return Some(ResolvedRoot {
                path: join(home?.to_path_buf(), rest.trim_start_matches('/')),
                from_env: None,
            });
        }
        let variable = candidate.strip_prefix('$')?;
        let (name, relative) = variable.split_once('/').unwrap_or((variable, ""));
        Some(ResolvedRoot {
            path: join(lookup?(name)?, relative),
            from_env: Some(name.to_owned()),
        })
    })
}

pub fn layout_path(root: &Path, template: &str) -> PathBuf {
    if template == "." {
        root.to_path_buf()
    } else {
        root.join(template)
    }
}
