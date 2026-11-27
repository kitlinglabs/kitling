//! Maps changed repository paths to the packages the default gate lints and tests: the
//! packages a change touches, every workspace package that depends on them, and, for packages
//! listed in [`TestRules::module_scoped`], only the changed modules' tests.

use std::collections::{BTreeMap, BTreeSet};

use crate::config::{ModuleScope, TestRules, path_listed};

/// One workspace member, as `cargo metadata --no-deps` describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Package {
    pub name: String,
    /// The manifest's directory relative to the repository root, ending in `/` (`crates/a/`);
    /// empty for a package at the root.
    pub dir: String,
    /// The workspace members it depends on (normal, build, or dev).
    pub dependencies: BTreeSet<String>,
}

/// Which of one package's tests run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PackageTests {
    /// The whole suite.
    All,
    /// Only tests whose path starts with one of these modules (`presentation::routes::usage`).
    Modules(BTreeSet<String>),
}

/// What the default gate lints and tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    /// Everything (`--workspace`), for `--full` or a change that affects every package.
    Workspace { reason: String },
    /// The packages a change touches and their dependents.
    Packages(PackageScope),
}

/// The packages a change reaches.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PackageScope {
    /// Packages with a changed file: linted with `--all-targets`.
    pub changed: BTreeSet<String>,
    /// Packages whose tests run, and which of them.
    pub tests: BTreeMap<String, PackageTests>,
    /// One line per tested package saying what runs and why.
    pub reasons: Vec<String>,
}

impl Scope {
    /// One line per decision, for the log.
    #[must_use]
    pub fn describe(&self) -> Vec<String> {
        match self {
            Self::Workspace { reason } => vec![format!("whole workspace ({reason})")],
            Self::Packages(scope) if scope.tests.is_empty() => {
                vec!["no package changed".to_owned()]
            }
            Self::Packages(scope) => scope.reasons.clone(),
        }
    }
}

/// How many paths a reason names before summarizing the rest.
const REASON_PATHS: usize = 3;

/// The lockfile entries (by name) that differ between two `Cargo.lock` texts, when every one of
/// them is a path package and nothing else in the file changed.
///
/// A path package's entry (it has no `source`) changes when its dependency list changes, which
/// its own manifest change already explains, so the caller can scope the change to those
/// packages. A registry or git package added, removed, or changed (a version bump, a new
/// dependency, another revision), a change outside the `[[package]]` entries, or an unparsable
/// file returns `None`: the change stays workspace-wide.
#[must_use]
pub fn lock_change_packages(before: &str, after: &str) -> Option<BTreeSet<String>> {
    let (before_rest, before) = lock_entries(before)?;
    let (after_rest, after) = lock_entries(after)?;
    if before_rest != after_rest {
        return None;
    }
    let mut changed = BTreeSet::new();
    for key in before.keys().chain(after.keys()) {
        let (old, new) = (before.get(key), after.get(key));
        if old == new {
            continue;
        }
        if old
            .into_iter()
            .chain(new)
            .any(|entry| entry.contains_key("source"))
        {
            return None;
        }
        changed.insert(key.0.clone());
    }
    Some(changed)
}

/// A lockfile's tables other than `package`, and its packages by (name, version).
type LockEntries = (toml::Table, BTreeMap<(String, String), toml::Table>);

fn lock_entries(text: &str) -> Option<LockEntries> {
    let mut table: toml::Table = text.parse().ok()?;
    let packages = match table.remove("package") {
        None => Vec::new(),
        Some(toml::Value::Array(packages)) => packages,
        Some(_) => return None,
    };
    let mut entries = BTreeMap::new();
    for package in packages {
        let toml::Value::Table(package) = package else {
            return None;
        };
        let name = package.get("name")?.as_str()?.to_owned();
        let version = package.get("version")?.as_str()?.to_owned();
        entries.insert((name, version), package);
    }
    Some((table, entries))
}

/// Scopes the default gate for `changed` repository-relative paths.
///
/// `includes` maps a source file (relative to its package's [`ModuleScope::source_dir`]) to
/// the file that includes it with `#[path = "…"]`, so the included file maps to the including
/// module; read it with [`path_includes`]. A path in no package and not listed in
/// [`TestRules::workspace_wide`] (documentation, scripts) needs no test.
#[must_use]
pub fn select<S: AsRef<str>>(
    packages: &[Package],
    rules: &TestRules,
    changed: &[S],
    includes: &BTreeMap<String, String>,
) -> Scope {
    let mut tests: BTreeMap<String, PackageTests> = BTreeMap::new();
    let mut why: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for path in changed {
        let path = path.as_ref();
        if path_listed(rules.workspace_wide, path) {
            return Scope::Workspace {
                reason: format!("{path} changed"),
            };
        }
        let Some(package) = owner(packages, path) else {
            continue;
        };
        let selected = rules
            .module_scoped
            .iter()
            .find(|scoped| scoped.package == package.name)
            .and_then(|scoped| changed_module(scoped, path, includes))
            .map_or(PackageTests::All, |module| {
                PackageTests::Modules(BTreeSet::from([module]))
            });
        merge(&mut tests, &package.name, selected);
        why.entry(package.name.clone())
            .or_default()
            .push(path.to_owned());
    }

    let changed: BTreeSet<String> = tests.keys().cloned().collect();
    let mut reverse: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for dependent in dependents(packages, &changed) {
        let causes: Vec<String> = packages
            .iter()
            .find(|package| package.name == dependent)
            .map(|package| {
                package
                    .dependencies
                    .iter()
                    .filter(|dependency| {
                        tests.contains_key(*dependency) || reverse.contains_key(*dependency)
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        tests.insert(dependent.clone(), PackageTests::All);
        reverse.insert(dependent, causes);
    }

    for scoped in rules.module_scoped {
        if let Some(PackageTests::Modules(modules)) = tests.get_mut(scoped.package) {
            modules.extend(scoped.always.iter().map(|module| (*module).to_owned()));
        }
    }

    let reasons = tests
        .iter()
        .map(|(name, selected)| {
            let what = match selected {
                PackageTests::All => "all tests".to_owned(),
                PackageTests::Modules(modules) => format!(
                    "tests under {}",
                    modules.iter().cloned().collect::<Vec<_>>().join(", ")
                ),
            };
            let mut causes = Vec::new();
            if let Some(paths) = why.get(name) {
                causes.push(format!("changed {}", summarize(paths)));
            }
            if let Some(dependencies) = reverse.get(name).filter(|list| !list.is_empty()) {
                causes.push(format!("depends on {}", dependencies.join(", ")));
            }
            format!("{name}: {what} ({})", causes.join("; "))
        })
        .collect();
    Scope::Packages(PackageScope {
        changed,
        tests,
        reasons,
    })
}

fn summarize(paths: &[String]) -> String {
    let shown = paths.iter().take(REASON_PATHS).cloned().collect::<Vec<_>>();
    let rest = paths.len().saturating_sub(REASON_PATHS);
    if rest == 0 {
        shown.join(", ")
    } else {
        format!("{} and {rest} more", shown.join(", "))
    }
}

/// Widens `package`'s selection by `selected`: the whole suite absorbs any module list.
fn merge(tests: &mut BTreeMap<String, PackageTests>, package: &str, selected: PackageTests) {
    match (tests.get_mut(package), selected) {
        (None, selected) => {
            tests.insert(package.to_owned(), selected);
        }
        (Some(PackageTests::All), _) => {}
        (Some(existing), PackageTests::All) => *existing = PackageTests::All,
        (Some(PackageTests::Modules(existing)), PackageTests::Modules(added)) => {
            existing.extend(added);
        }
    }
}

/// The package whose directory holds `path` (the deepest, for nested packages).
fn owner<'a>(packages: &'a [Package], path: &str) -> Option<&'a Package> {
    packages
        .iter()
        .filter(|package| path.starts_with(&package.dir))
        .max_by_key(|package| package.dir.len())
}

/// Every workspace package that depends, directly or not, on one of `changed`, in dependency
/// order (a package after the packages it depends on). A changed package that depends on
/// another changed package is included too: it needs its whole suite.
fn dependents(packages: &[Package], changed: &BTreeSet<String>) -> Vec<String> {
    let mut reached: BTreeSet<String> = BTreeSet::new();
    let mut order = Vec::new();
    loop {
        let next: Vec<String> = packages
            .iter()
            .filter(|package| !reached.contains(&package.name))
            .filter(|package| {
                package
                    .dependencies
                    .iter()
                    .any(|name| changed.contains(name) || reached.contains(name))
            })
            .map(|package| package.name.clone())
            .collect();
        if next.is_empty() {
            return order;
        }
        reached.extend(next.iter().cloned());
        order.extend(next);
    }
}

/// The module a changed path in a module-scoped package narrows to, or `None` when the change
/// needs the package's whole suite (shared infrastructure, the crate root, a non-Rust file, or
/// anything outside the source directory).
fn changed_module(
    scoped: &ModuleScope,
    path: &str,
    includes: &BTreeMap<String, String>,
) -> Option<String> {
    if path_listed(scoped.shared, path) {
        return None;
    }
    let relative = path.strip_prefix(scoped.source_dir)?;
    module_path(relative, includes)
}

/// How deep `#[path]` includes are followed before giving up (whole suite).
const MAX_INCLUDE_DEPTH: usize = 8;

/// The module path of a source file relative to the crate root's directory: `a/b.rs`,
/// `a/b/mod.rs`, `a/b_tests.rs`, and `a/b/tests.rs` are all `a::b`, and a file included with
/// `#[path]` is its includer's module. `None` for the crate root or a non-Rust file.
#[must_use]
pub fn module_path(relative: &str, includes: &BTreeMap<String, String>) -> Option<String> {
    let mut file = relative;
    for _ in 0..MAX_INCLUDE_DEPTH {
        match includes.get(file) {
            Some(parent) => file = parent,
            None => return file_module(file),
        }
    }
    None
}

fn file_module(file: &str) -> Option<String> {
    let stem = file.strip_suffix(".rs")?;
    let mut parts: Vec<&str> = stem.split('/').collect();
    let last = parts.pop()?;
    let name = last.strip_suffix("_tests").unwrap_or(last);
    match name {
        "mod" | "tests" => {}
        // The crate root (and its `#[path]` test file) is shared by every module.
        "main" | "lib" if parts.is_empty() => return None,
        _ => parts.push(name),
    }
    (!parts.is_empty() && parts.iter().all(|part| !part.is_empty())).then(|| parts.join("::"))
}

/// Reads which sibling file includes each changed `.rs` file of a module-scoped package with
/// `#[path = "<name>"]`, keyed and valued relative to that package's source directory, so
/// [`module_path`] can map an included file to its includer. Unreadable files are skipped.
#[must_use]
pub fn path_includes<S: AsRef<str>>(
    root: &std::path::Path,
    rules: &TestRules,
    changed: &[S],
) -> BTreeMap<String, String> {
    let mut includes = BTreeMap::new();
    let mut pending: Vec<(&ModuleScope, String)> = Vec::new();
    for path in changed {
        let path = path.as_ref();
        for scoped in rules.module_scoped {
            if let Some(relative) = path.strip_prefix(scoped.source_dir) {
                pending.push((scoped, relative.to_owned()));
            }
        }
    }
    let mut seen = BTreeSet::new();
    while let Some((scoped, relative)) = pending.pop() {
        if !seen.insert((scoped.package, relative.clone())) {
            continue;
        }
        let Some(parent) = includer_of(root, scoped, &relative) else {
            continue;
        };
        includes.insert(relative, parent.clone());
        pending.push((scoped, parent));
    }
    includes
}

fn is_rust(name: &str) -> bool {
    std::path::Path::new(name)
        .extension()
        .is_some_and(|extension| extension == "rs")
}

/// The sibling `.rs` file declaring `#[path = "<file name>"]` for `relative`.
fn includer_of(root: &std::path::Path, scoped: &ModuleScope, relative: &str) -> Option<String> {
    let (directory, name) = relative.rsplit_once('/').unwrap_or(("", relative));
    if !is_rust(name) {
        return None;
    }
    let absolute = root.join(scoped.source_dir).join(directory);
    let attribute = format!("#[path = \"{name}\"]");
    let mut siblings: Vec<String> = std::fs::read_dir(&absolute)
        .ok()?
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|sibling| is_rust(sibling) && sibling != name)
        .collect();
    siblings.sort();
    siblings.into_iter().find_map(|sibling| {
        let text = std::fs::read_to_string(absolute.join(&sibling)).ok()?;
        text.contains(&attribute).then(|| {
            if directory.is_empty() {
                sibling
            } else {
                format!("{directory}/{sibling}")
            }
        })
    })
}

#[cfg(test)]
mod tests {
    use super::{Package, PackageScope, PackageTests, Scope, module_path, path_includes, select};
    use crate::config::{ModuleScope, TestRules};
    use std::collections::{BTreeMap, BTreeSet};

    const RULES: TestRules = TestRules {
        workspace_wide: &["Cargo.toml", "Cargo.lock", ".cargo/", "patches/"],
        module_scoped: &[ModuleScope {
            package: "app",
            source_dir: "apps/desktop/src/",
            shared: &[
                "apps/desktop/src/application/",
                "apps/desktop/src/presentation/shell/",
                "apps/desktop/src/presentation/mod.rs",
            ],
            always: &["presentation::verify"],
        }],
    };

    fn package(name: &str, dir: &str, dependencies: &[&str]) -> Package {
        Package {
            name: name.to_owned(),
            dir: dir.to_owned(),
            dependencies: dependencies.iter().map(|name| (*name).to_owned()).collect(),
        }
    }

    /// `domain` <- `storage` <- `app`, `domain` <- `cli`; `tool` stands alone.
    fn workspace() -> Vec<Package> {
        vec![
            package("domain", "crates/domain/", &[]),
            package("storage", "crates/storage/", &["domain"]),
            package("app", "apps/desktop/", &["domain", "storage"]),
            package("cli", "apps/cli/", &["domain"]),
            package("tool", "xtask/", &[]),
        ]
    }

    fn scope(changed: &[&str]) -> Scope {
        select(&workspace(), &RULES, changed, &BTreeMap::new())
    }

    fn packages(scope: &Scope) -> &PackageScope {
        match scope {
            Scope::Packages(packages) => packages,
            Scope::Workspace { reason } => panic!("expected packages, got workspace: {reason}"),
        }
    }

    fn modules(values: &[&str]) -> PackageTests {
        PackageTests::Modules(values.iter().map(|value| (*value).to_owned()).collect())
    }

    #[test]
    fn a_route_change_runs_only_its_modules_and_the_registry() {
        let selected = scope(&[
            "apps/desktop/src/presentation/routes/usage/usage_view.rs",
            "apps/desktop/src/presentation/routes/usage/usage_presenters_tests.rs",
        ]);
        let selected = packages(&selected);
        assert_eq!(selected.changed, BTreeSet::from(["app".to_owned()]));
        assert_eq!(
            selected.tests,
            BTreeMap::from([(
                "app".to_owned(),
                modules(&[
                    "presentation::routes::usage::usage_presenters",
                    "presentation::routes::usage::usage_view",
                    "presentation::verify",
                ])
            )])
        );
        assert_eq!(selected.reasons.len(), 1);
        assert!(
            selected.reasons[0].contains("usage_view.rs"),
            "{:?}",
            selected.reasons
        );
    }

    #[test]
    fn shared_infrastructure_or_a_non_source_path_runs_the_whole_suite() {
        for path in [
            "apps/desktop/src/application/catalog.rs",
            "apps/desktop/src/presentation/shell/window.rs",
            "apps/desktop/src/presentation/mod.rs",
            "apps/desktop/src/main.rs",
            "apps/desktop/src/presentation/theme.json",
            "apps/desktop/Cargo.toml",
            "apps/desktop/tests/fixtures/library-source/fixture.json",
        ] {
            let selected = scope(&[
                "apps/desktop/src/presentation/routes/usage/usage_view.rs",
                path,
            ]);
            assert_eq!(
                packages(&selected).tests.get("app"),
                Some(&PackageTests::All),
                "{path}"
            );
        }
    }

    #[test]
    fn a_crate_change_tests_it_and_every_dependent_in_full() {
        let selected = scope(&[
            "crates/storage/src/lib.rs",
            "apps/desktop/src/presentation/routes/usage/usage_view.rs",
        ]);
        let selected = packages(&selected);
        assert_eq!(
            selected.changed,
            BTreeSet::from(["app".to_owned(), "storage".to_owned()])
        );
        assert_eq!(
            selected.tests,
            BTreeMap::from([
                ("app".to_owned(), PackageTests::All),
                ("storage".to_owned(), PackageTests::All),
            ]),
            "the app depends on storage, so its module scope widens to all"
        );

        let selected = scope(&["crates/domain/src/lib.rs"]);
        let selected = packages(&selected);
        assert_eq!(
            selected.tests.keys().collect::<Vec<_>>(),
            ["app", "cli", "domain", "storage"]
        );
        assert_eq!(selected.changed, BTreeSet::from(["domain".to_owned()]));
        assert!(
            selected
                .reasons
                .iter()
                .any(|reason| reason.starts_with("app: all tests (depends on")),
            "{:?}",
            selected.reasons
        );
    }

    const LOCK: &str = r#"
version = 4

[[package]]
name = "anyhow"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "aa"

[[package]]
name = "core"
version = "0.1.0"

[[package]]
name = "app"
version = "0.1.0"
dependencies = [
 "core",
]
"#;

    #[test]
    fn a_lock_change_confined_to_path_packages_names_them() {
        let after = LOCK.replace(" \"core\",\n]", " \"anyhow\",\n \"core\",\n]");
        assert_eq!(
            super::lock_change_packages(LOCK, &after),
            Some(BTreeSet::from(["app".to_owned()]))
        );
        assert_eq!(
            super::lock_change_packages(LOCK, LOCK),
            Some(BTreeSet::new())
        );
    }

    #[test]
    fn a_registry_or_format_change_in_the_lock_stays_workspace_wide() {
        let bumped = LOCK.replace("1.0.0", "1.0.1");
        let added = format!(
            "{LOCK}\n[[package]]\nname = \"serde\"\nversion = \"1.0.0\"\n\
             source = \"registry+https://github.com/rust-lang/crates.io-index\"\n"
        );
        let format = LOCK.replace("version = 4", "version = 3");
        for after in [bumped.as_str(), &added, &format, "not toml ["] {
            assert_eq!(super::lock_change_packages(LOCK, after), None, "{after}");
        }
    }

    #[test]
    fn workspace_wide_paths_select_everything_and_others_nothing() {
        for path in [
            "Cargo.lock",
            "Cargo.toml",
            ".cargo/config.toml",
            "patches/gpui/src/a.rs",
        ] {
            assert!(matches!(scope(&[path]), Scope::Workspace { .. }), "{path}");
        }
        let selected = scope(&[
            "docs/agent-verification.md",
            "scripts/verify-gate.sh",
            "apps/Cargo.toml.bak",
        ]);
        assert_eq!(*packages(&selected), PackageScope::default());
        assert_eq!(selected.describe(), ["no package changed"]);
        let selected = scope(&["xtask/src/main.rs"]);
        assert_eq!(
            packages(&selected).tests,
            BTreeMap::from([("tool".to_owned(), PackageTests::All)])
        );
    }

    #[test]
    fn source_files_map_to_their_module() {
        let none = BTreeMap::new();
        for (file, module) in [
            (
                "presentation/routes/usage/usage_view.rs",
                Some("presentation::routes::usage::usage_view"),
            ),
            (
                "presentation/routes/usage/usage_view_tests.rs",
                Some("presentation::routes::usage::usage_view"),
            ),
            (
                "presentation/routes/usage/mod.rs",
                Some("presentation::routes::usage"),
            ),
            (
                "presentation/routes/resource_editor/tests.rs",
                Some("presentation::routes::resource_editor"),
            ),
            (
                "presentation/routes/resources/version_history/tests.rs",
                Some("presentation::routes::resources::version_history"),
            ),
            ("presentation/theme.json", None),
            ("main.rs", None),
            ("lib.rs", None),
            ("main_tests.rs", None),
        ] {
            assert_eq!(module_path(file, &none).as_deref(), module, "{file}");
        }
        let includes = BTreeMap::from([
            (
                "routes/context_view_mutations.rs".to_owned(),
                "routes/context_view.rs".to_owned(),
            ),
            ("routes/a.rs".to_owned(), "routes/b.rs".to_owned()),
            ("routes/b.rs".to_owned(), "routes/a.rs".to_owned()),
        ]);
        assert_eq!(
            module_path("routes/context_view_mutations.rs", &includes).as_deref(),
            Some("routes::context_view")
        );
        assert_eq!(
            module_path("routes/a.rs", &includes),
            None,
            "an include cycle runs all"
        );
    }

    #[test]
    fn path_includes_are_read_from_siblings() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let routes = temp.path().join("apps/desktop/src/presentation/routes");
        std::fs::create_dir_all(&routes)?;
        std::fs::write(
            routes.join("context_view.rs"),
            "#[path = \"context_view_render.rs\"]\nmod render;\n",
        )?;
        std::fs::write(routes.join("context_view_render.rs"), "fn a() {}")?;
        std::fs::write(routes.join("other.rs"), "fn b() {}")?;
        let changed = [
            "apps/desktop/src/presentation/routes/context_view_render.rs",
            "apps/desktop/src/presentation/routes/other.rs",
        ];
        let includes = path_includes(temp.path(), &RULES, &changed);
        assert_eq!(
            includes,
            BTreeMap::from([(
                "presentation/routes/context_view_render.rs".to_owned(),
                "presentation/routes/context_view.rs".to_owned()
            )])
        );
        let selected = select(&workspace(), &RULES, &changed, &includes);
        assert_eq!(
            packages(&selected).tests.get("app"),
            Some(&modules(&[
                "presentation::routes::context_view",
                "presentation::routes::other",
                "presentation::verify",
            ]))
        );
        Ok(())
    }
}
