//! Maps changed repository paths to the scenarios that cover them.

use crate::config::SelectionRules;
use std::collections::BTreeSet;

/// Which scenarios a set of changes needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selection {
    /// No change to the app or its shared directories: the runner is skipped.
    None,
    /// Every registered scenario.
    All,
    /// Scenario globs such as `resources/*`.
    Globs(BTreeSet<String>),
}

impl Selection {
    /// Adds explicitly requested globs, which widen any selection except `All`.
    #[must_use]
    pub fn with_globs(self, globs: &[String]) -> Self {
        if globs.is_empty() {
            return self;
        }
        match self {
            Self::All => Self::All,
            Self::None => Self::Globs(globs.iter().cloned().collect()),
            Self::Globs(mut existing) => {
                existing.extend(globs.iter().cloned());
                Self::Globs(existing)
            }
        }
    }
}

/// Explicit `--scenario` globs that match no registered scenario.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnmatchedGlobs {
    pub globs: Vec<String>,
    pub available: Vec<String>,
}

/// Resolves `derived` (from `--changed`, or `All`/`None` without it) and `explicit` globs
/// against the `registered` scenario ids.
///
/// A route prefix derived from the diff that matches no registered scenario (a route without
/// scenarios yet, such as `setup`) widens to every scenario, so a change is never verified by
/// running nothing. An explicit glob that matches nothing is the caller's mistake.
///
/// # Errors
///
/// Returns [`UnmatchedGlobs`] when an explicit glob matches no registered scenario.
pub fn resolve(
    derived: Selection,
    explicit: &[String],
    registered: &[String],
) -> Result<Selection, UnmatchedGlobs> {
    let matches_any = |glob: &String| registered.iter().any(|id| glob_matches(glob, id));
    let unmatched: Vec<String> = explicit
        .iter()
        .filter(|glob| !matches_any(glob))
        .cloned()
        .collect();
    if !unmatched.is_empty() {
        return Err(UnmatchedGlobs {
            globs: unmatched,
            available: registered.to_vec(),
        });
    }
    let derived = match derived {
        Selection::Globs(globs) if !globs.iter().all(matches_any) => Selection::All,
        other => other,
    };
    Ok(derived.with_globs(explicit))
}

/// Whether `id` matches `glob`, where `*` matches any run of characters (including `/`) and
/// every other character matches itself. Mirrors `gpui_verify::scenario::glob_matches`, which
/// the runner applies (this crate does not depend on GPUI); both carry the same test cases.
#[must_use]
pub fn glob_matches(glob: &str, id: &str) -> bool {
    let mut parts = glob.split('*');
    let Some(first) = parts.next() else {
        return id.is_empty();
    };
    let Some(mut rest) = id.strip_prefix(first) else {
        return false;
    };
    let parts: Vec<&str> = parts.collect();
    let Some((last, middle)) = parts.split_last() else {
        // No `*`: the whole id must equal the glob.
        return rest.is_empty();
    };
    for part in middle {
        match rest.find(part) {
            Some(at) => rest = &rest[at + part.len()..],
            None => return false,
        }
    }
    rest.len() >= last.len() && rest.ends_with(last)
}

/// What one changed path asks for.
enum PathImpact {
    Unrelated,
    All,
    Glob(String),
}

/// Selects scenarios for `changed` repository-relative paths under `rules`.
///
/// A route directory selects its scenario prefix; any other app path (including files directly
/// under the routes' directory) or any shared path selects all.
#[must_use]
pub fn select<S: AsRef<str>>(rules: &SelectionRules, changed: &[S]) -> Selection {
    let mut globs = BTreeSet::new();
    for path in changed {
        match impact(rules, path.as_ref()) {
            PathImpact::Unrelated => {}
            PathImpact::All => return Selection::All,
            PathImpact::Glob(glob) => {
                globs.insert(glob);
            }
        }
    }
    if globs.is_empty() {
        Selection::None
    } else {
        Selection::Globs(globs)
    }
}

fn impact(rules: &SelectionRules, path: &str) -> PathImpact {
    // The routes may live in a shared directory (a presentation crate), so they come first.
    let in_routes = path.starts_with(rules.routes_dir);
    if !in_routes && rules.shared_dirs.iter().any(|dir| path.starts_with(dir)) {
        return PathImpact::All;
    }
    if !in_routes && !path.starts_with(rules.app_dir) {
        return PathImpact::Unrelated;
    }
    let Some((route, _rest)) = path
        .strip_prefix(rules.routes_dir)
        .and_then(|rest| rest.split_once('/'))
    else {
        return PathImpact::All;
    };
    rules
        .route_prefixes
        .iter()
        .find(|(directory, _)| *directory == route)
        .map_or(PathImpact::All, |(_, prefix)| {
            PathImpact::Glob(format!("{prefix}/*"))
        })
}

#[cfg(test)]
mod tests {
    use super::{Selection, UnmatchedGlobs, resolve};
    use crate::config::SelectionRules;
    use std::collections::BTreeSet;

    const RULES: SelectionRules = SelectionRules {
        app_dir: "apps/desktop/",
        shared_dirs: &["crates/"],
        routes_dir: "apps/desktop/src/presentation/routes/",
        route_prefixes: &[
            ("library", "resources"),
            ("resources", "resources"),
            ("settings", "settings"),
            ("setup", "setup"),
            ("usage", "usage"),
        ],
    };

    fn select<S: AsRef<str>>(changed: &[S]) -> Selection {
        super::select(&RULES, changed)
    }

    fn globs(values: &[&str]) -> Selection {
        Selection::Globs(values.iter().map(|value| (*value).to_owned()).collect())
    }

    #[test]
    fn unrelated_changes_select_nothing() {
        assert_eq!(select::<&str>(&[]), Selection::None);
        assert_eq!(
            select(&["docs/agent-verification.md", "xtask/src/main.rs"]),
            Selection::None
        );
    }

    #[test]
    fn route_changes_select_that_route() {
        assert_eq!(
            select(&[
                "apps/desktop/src/presentation/routes/settings/settings_view.rs",
                "apps/desktop/src/presentation/routes/library/library_route.rs",
                "apps/desktop/src/presentation/routes/resources/nested/deep.rs",
                "README.md",
            ]),
            globs(&["resources/*", "settings/*"])
        );
    }

    #[test]
    fn shared_desktop_and_crate_changes_select_all() {
        for path in [
            "apps/desktop/src/presentation/theme.json",
            "apps/desktop/src/presentation/routes/mod.rs",
            "apps/desktop/src/presentation/routes/brand_new_route/view.rs",
            "apps/desktop/src/presentation/routes/search/global_search_route.rs",
            "apps/desktop/src/main.rs",
            "apps/desktop/Cargo.toml",
            "crates/domain/src/lib.rs",
        ] {
            assert_eq!(
                select(&["apps/desktop/src/presentation/routes/usage/a.rs", path]),
                Selection::All,
                "{path}"
            );
        }
    }

    #[test]
    fn explicit_globs_widen_a_selection() {
        let explicit = vec!["adhoc/*".to_owned()];
        assert_eq!(Selection::None.with_globs(&explicit), globs(&["adhoc/*"]));
        assert_eq!(Selection::All.with_globs(&explicit), Selection::All);
        assert_eq!(
            globs(&["settings/*"]).with_globs(&explicit),
            Selection::Globs(BTreeSet::from([
                "adhoc/*".to_owned(),
                "settings/*".to_owned()
            ]))
        );
        assert_eq!(Selection::None.with_globs(&[]), Selection::None);
    }

    fn registered() -> Vec<String> {
        ["resources/empty", "resources/search", "settings/general"]
            .map(str::to_owned)
            .into()
    }

    #[test]
    fn a_derived_prefix_without_scenarios_widens_to_all() {
        let derived = select(&["apps/desktop/src/presentation/routes/setup/step.rs"]);
        assert_eq!(derived, globs(&["setup/*"]));
        assert_eq!(resolve(derived, &[], &registered()), Ok(Selection::All));

        let derived = select(&["apps/desktop/src/presentation/routes/settings/view.rs"]);
        assert_eq!(
            resolve(derived, &[], &registered()),
            Ok(globs(&["settings/*"]))
        );
    }

    #[test]
    fn an_explicit_glob_without_scenarios_is_an_error() {
        let explicit = vec!["settings/*".to_owned(), "setup/*".to_owned()];
        assert_eq!(
            resolve(Selection::None, &explicit, &registered()),
            Err(UnmatchedGlobs {
                globs: vec!["setup/*".to_owned()],
                available: registered(),
            })
        );
        assert_eq!(
            resolve(Selection::None, &explicit[..1], &registered()),
            Ok(globs(&["settings/*"]))
        );
        assert_eq!(
            resolve(Selection::None, &[], &registered()),
            Ok(Selection::None)
        );
    }

    #[test]
    fn globs_match_like_the_runner() {
        use super::glob_matches;
        let cases = [
            ("resources/empty", "resources/empty", true),
            ("resources/empty", "resources/empty-ish", false),
            ("resources/*", "resources/empty", true),
            ("resources/*", "settings/general", false),
            ("*", "settings/general", true),
            ("*/general", "settings/general", true),
            ("*e*", "settings/general", true),
            ("re*ed", "resources/populated", true),
            ("re*ed", "resources/populated/x", false),
            ("ab*ba", "aba", false),
            ("ab*ba", "abba", true),
            ("", "", true),
            ("", "x", false),
        ];
        for (glob, id, expected) in cases {
            assert_eq!(glob_matches(glob, id), expected, "{glob} vs {id}");
        }
    }

    #[test]
    fn routes_in_a_shared_crate_select_only_their_scenarios() {
        const RULES: SelectionRules = SelectionRules {
            app_dir: "apps/desktop/",
            shared_dirs: &["crates/"],
            routes_dir: "crates/desktop-features/src/routes/",
            route_prefixes: &[("usage", "usage")],
        };
        let globs = |path: &str| match super::select(&RULES, &[path]) {
            Selection::Globs(globs) => globs.into_iter().collect::<Vec<_>>(),
            other => panic!("{path}: {other:?}"),
        };
        assert_eq!(
            globs("crates/desktop-features/src/routes/usage/usage_view.rs"),
            ["usage/*"]
        );
        assert!(matches!(
            super::select(&RULES, &["crates/desktop-features/src/shell/menu_bar.rs"]),
            Selection::All
        ));
        assert!(matches!(
            super::select(
                &RULES,
                &["crates/desktop-features/src/routes/search/view.rs"]
            ),
            Selection::All
        ));
    }
}
