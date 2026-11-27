//! `cargo xtask arch`: checks that dependencies point inward, as the layer rules in
//! `docs/ddd-architecture-plan.md` and architecture.md ("Crates and dependency direction")
//! require.
//!
//! Two checks:
//!
//! - Workspace crates: from `cargo metadata`, each core crate depends only on the workspace
//!   crates its layer allows, and none depends on GPUI.
//! - The desktop crate: no layer under `apps/desktop/src` names a path in its "must not"
//!   column (`crate::presentation` from `application/` is a violation, and so on). The
//!   application layer may name `runtime`'s harness and storage value types, since `runtime`'s
//!   API is typed with them.
//!
//! Known violations live in [`ALLOWLIST`] with a count each. The list is a ratchet: a new
//! violation, or more of an allowlisted one, fails; so does an entry that overstates what is
//! left, so a fix must shrink the list (`--prune` does that, and never adds).

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command as ProcessCommand,
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use super::{EXIT_REGRESSION, failure};
use crate::support::fs::repo_root;

/// The allowlist, relative to the repository root.
pub const ALLOWLIST: &str = "xtask/arch-allowlist.toml";

/// The desktop crate's sources, relative to the repository root.
const DESKTOP_SRC: &str = "apps/desktop/src";

/// `cargo xtask arch` options.
#[derive(Debug, Default, clap::Args)]
pub struct Options {
    /// Lower or remove allowlist entries that overstate what is left. Never adds an entry.
    #[arg(long)]
    pub prune: bool,
}

/// Each layered crate, the workspace crates it may depend on, and whether it may use GPUI.
/// Only normal dependencies count: a dev-dependency serves tests, which may reach anything.
/// Crates missing here (the apps, `xtask`, the verify tooling) are composition roots or tools
/// and may depend on anything.
const CRATE_RULES: &[(&str, &[&str], Gpui)] = &[
    ("domain", &[], Gpui::Forbidden),
    ("engine", &["domain"], Gpui::Forbidden),
    ("harnesses", &["domain", "engine"], Gpui::Forbidden),
    ("storage", &["domain", "engine"], Gpui::Forbidden),
    ("protocol", &["domain", "engine"], Gpui::Forbidden),
    // Runtime layer: storage's persistence composed with Harness delivery.
    (
        "library-backend",
        &["domain", "engine", "harnesses", "storage"],
        Gpui::Forbidden,
    ),
    // Runtime layer: agent CLIs run headless for eval trials. Only `runtime` (and the apps,
    // which have no rule) may depend on it.
    (
        "eval-runner",
        &["domain", "engine", "harnesses"],
        Gpui::Forbidden,
    ),
    (
        "runtime",
        &[
            "domain",
            "engine",
            "harnesses",
            "storage",
            "library-backend",
            "eval-runner",
            "protocol",
        ],
        Gpui::Forbidden,
    ),
    // The desktop's leaf UI: tokens, themes, primitives. Nothing of the app's.
    ("desktop-ui", &[], Gpui::Allowed),
    // The desktop's application layer: GPUI state and tasks over the core and `runtime`,
    // never rendering (no `desktop-ui`) and never an adapter (`storage`, `harnesses`,
    // `library-backend`): it reaches Harnesses through `runtime::harness_host`.
    (
        "desktop-app",
        &["domain", "engine", "runtime"],
        Gpui::Allowed,
    ),
];

/// Whether a crate may depend on GPUI (any `gpui*` package).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Gpui {
    Allowed,
    Forbidden,
}

/// One rule for the desktop crate's layers.
struct LayerRule {
    name: &'static str,
    /// The files it covers: paths under `apps/desktop/src`, a trailing `/` for a directory.
    files: &'static [&'static str],
    /// Files it never covers, such as the composition root.
    exempt: &'static [&'static str],
    /// The paths those files must not name: `crate::presentation` also forbids every path
    /// below it.
    forbidden: &'static [&'static str],
    /// Whether test files and inline `#[cfg(test)] mod` blocks count.
    tests: bool,
}

const LAYER_RULES: &[LayerRule] = &[LayerRule {
    name: "infrastructure-to-presentation",
    files: &["infrastructure/"],
    exempt: &[],
    forbidden: &["crate::presentation", "desktop_features"],
    tests: true,
}];

/// One kind of violation in one file, as the allowlist records it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Key {
    pub rule: String,
    pub file: String,
    pub target: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Allowlist {
    #[serde(default, rename = "violation")]
    violations: Vec<Entry>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Entry {
    #[serde(flatten)]
    key: Key,
    count: usize,
}

/// `cargo xtask arch`.
///
/// # Errors
///
/// Fails when a violation is new or grew, when an allowlist entry overstates what is left
/// (without `--prune`), or when `cargo metadata` or a source file cannot be read.
pub fn run(options: &Options) -> Result<()> {
    let root = repo_root()?;
    let mut found = crate_violations(&cargo_metadata(&root)?)?;
    found.extend(desktop_violations(&root.join(DESKTOP_SRC))?);
    let allowlist_path = root.join(ALLOWLIST);
    let allowed = load_allowlist(&allowlist_path)?;
    let report = compare(&found, &allowed);
    if options.prune && !report.stale.is_empty() {
        write_allowlist(&allowlist_path, &pruned(&found, &allowed))?;
        eprintln!("arch: pruned {} allowlist entries", report.stale.len());
    } else {
        for line in &report.stale {
            eprintln!("arch: stale allowlist entry (run `cargo xtask arch --prune`): {line}");
        }
    }
    for line in &report.new {
        eprintln!("arch: violation: {line}");
    }
    let left: usize = found.values().sum();
    eprintln!(
        "arch: {left} allowlisted violations left in {} entries",
        found.len()
    );
    if !report.new.is_empty() || (!options.prune && !report.stale.is_empty()) {
        return Err(failure(
            EXIT_REGRESSION,
            format!(
                "architecture check failed: {} new, {} stale (see docs/ddd-architecture-plan.md)",
                report.new.len(),
                report.stale.len()
            ),
        ));
    }
    Ok(())
}

#[derive(Debug, Default)]
struct Report {
    new: Vec<String>,
    stale: Vec<String>,
}

fn describe(key: &Key, count: usize) -> String {
    format!("[{}] {} -> {} ({count})", key.rule, key.file, key.target)
}

fn compare(found: &BTreeMap<Key, usize>, allowed: &BTreeMap<Key, usize>) -> Report {
    let mut report = Report::default();
    for (key, &count) in found {
        let limit = allowed.get(key).copied().unwrap_or(0);
        if count > limit {
            report
                .new
                .push(format!("{} (allowlisted: {limit})", describe(key, count)));
        }
    }
    for (key, &limit) in allowed {
        let count = found.get(key).copied().unwrap_or(0);
        if count < limit {
            report
                .stale
                .push(format!("{} (allowlisted: {limit})", describe(key, count)));
        }
    }
    report
}

/// The allowlist lowered to what was found; never raised, never extended.
fn pruned(found: &BTreeMap<Key, usize>, allowed: &BTreeMap<Key, usize>) -> BTreeMap<Key, usize> {
    allowed
        .iter()
        .filter_map(|(key, &limit)| {
            let count = found.get(key).copied().unwrap_or(0).min(limit);
            (count > 0).then(|| (key.clone(), count))
        })
        .collect()
}

fn load_allowlist(path: &Path) -> Result<BTreeMap<Key, usize>> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => {
            return Err(error).with_context(|| format!("could not read {}", path.display()));
        }
    };
    let list: Allowlist =
        toml::from_str(&text).with_context(|| format!("could not parse {}", path.display()))?;
    let mut map = BTreeMap::new();
    for entry in list.violations {
        if map.insert(entry.key.clone(), entry.count).is_some() {
            bail!("{} lists {:?} twice", path.display(), entry.key);
        }
    }
    Ok(map)
}

fn write_allowlist(path: &Path, entries: &BTreeMap<Key, usize>) -> Result<()> {
    let list = Allowlist {
        violations: entries
            .iter()
            .map(|(key, &count)| Entry {
                key: key.clone(),
                count,
            })
            .collect(),
    };
    let body = toml::to_string(&list).context("could not serialize the allowlist")?;
    let text = format!(
        "# Known violations of the layer rules in docs/ddd-architecture-plan.md, checked by\n\
         # `cargo xtask arch`. This list may only shrink: fix a violation, then run\n\
         # `cargo xtask arch --prune`. Never add an entry.\n\n{body}"
    );
    fs::write(path, text).with_context(|| format!("could not write {}", path.display()))
}

fn cargo_metadata(root: &Path) -> Result<serde_json::Value> {
    let output = ProcessCommand::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
        .args(["metadata", "--format-version", "1", "--no-deps", "--locked"])
        .current_dir(root)
        .output()
        .context("could not run cargo metadata")?;
    if !output.status.success() {
        bail!(
            "cargo metadata failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    serde_json::from_slice(&output.stdout).context("could not parse cargo metadata")
}

/// Violations of [`CRATE_RULES`] in `metadata` (`cargo metadata --no-deps`).
fn crate_violations(metadata: &serde_json::Value) -> Result<BTreeMap<Key, usize>> {
    let packages = metadata["packages"]
        .as_array()
        .context("cargo metadata has no packages")?;
    let members: Vec<&str> = packages
        .iter()
        .filter_map(|package| package["name"].as_str())
        .collect();
    let mut found = BTreeMap::new();
    for package in packages {
        let Some(name) = package["name"].as_str() else {
            continue;
        };
        let Some((_, allowed, gpui)) = CRATE_RULES
            .iter()
            .find(|(crate_name, _, _)| *crate_name == name)
        else {
            continue;
        };
        let dependencies = package["dependencies"].as_array().into_iter().flatten();
        for dependency in dependencies {
            if dependency["kind"].as_str() == Some("dev") {
                continue;
            }
            let Some(dependency) = dependency["name"].as_str() else {
                continue;
            };
            let forbidden_member = members.contains(&dependency) && !allowed.contains(&dependency);
            let forbidden_gpui = *gpui == Gpui::Forbidden && dependency.starts_with("gpui");
            if forbidden_member || forbidden_gpui {
                let key = Key {
                    rule: "crates".to_owned(),
                    file: format!("crates/{name}/Cargo.toml"),
                    target: dependency.to_owned(),
                };
                *found.entry(key).or_insert(0) += 1;
            }
        }
    }
    Ok(found)
}

/// Violations of [`LAYER_RULES`] under `src`, the desktop crate's source directory.
fn desktop_violations(src: &Path) -> Result<BTreeMap<Key, usize>> {
    let mut files = Vec::new();
    collect_rust_files(src, &mut files)?;
    files.sort();
    let mut found = BTreeMap::new();
    for path in files {
        let relative = path
            .strip_prefix(src)
            .context("source file outside the source directory")?
            .to_string_lossy()
            .replace('\\', "/");
        let rules: Vec<&LayerRule> = LAYER_RULES
            .iter()
            .filter(|rule| covers(rule, &relative))
            .collect();
        if rules.is_empty() {
            continue;
        }
        let text = fs::read_to_string(&path)
            .with_context(|| format!("could not read {}", path.display()))?;
        let code = strip_comments(&text);
        let test_file = is_test_file(&relative);
        let production = strip_test_modules(&code);
        for rule in rules {
            if test_file && !rule.tests {
                continue;
            }
            let source = if rule.tests { &code } else { &production };
            for referenced in paths(source) {
                if let Some(target) = rule
                    .forbidden
                    .iter()
                    .find(|forbidden| within(&referenced, forbidden))
                {
                    let key = Key {
                        rule: rule.name.to_owned(),
                        file: format!("{DESKTOP_SRC}/{relative}"),
                        target: (*target).to_owned(),
                    };
                    *found.entry(key).or_insert(0) += 1;
                }
            }
        }
    }
    Ok(found)
}

fn collect_rust_files(dir: &Path, files: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(dir).with_context(|| format!("could not list {}", dir.display()))? {
        let path = entry?.path();
        if path.is_dir() {
            collect_rust_files(&path, files)?;
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            files.push(path);
        }
    }
    Ok(())
}

fn covers(rule: &LayerRule, relative: &str) -> bool {
    let matches = |pattern: &&str| {
        if pattern.ends_with('/') {
            relative.starts_with(pattern)
        } else {
            relative == *pattern
        }
    };
    rule.files.iter().any(matches) && !rule.exempt.iter().any(matches)
}

/// Whether `relative` is a test-only file by the crate's naming conventions.
fn is_test_file(relative: &str) -> bool {
    let name = relative.rsplit('/').next().unwrap_or(relative);
    name == "tests.rs"
        || name == "test_harness.rs"
        || name.ends_with("_tests.rs")
        || name.ends_with("test_support.rs")
        || relative.split('/').any(|part| part == "tests")
}

/// Whether `path` is `prefix` or a path below it.
fn within(path: &str, prefix: &str) -> bool {
    path.strip_prefix(prefix)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with("::"))
}

/// `text` without `//` comments (doc comments included). A `//` inside a string literal is
/// kept when the line has an odd number of quotes before it; block comments are kept.
fn strip_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.lines() {
        let mut cut = line.len();
        let mut search = 0;
        while let Some(offset) = line[search..].find("//") {
            let at = search + offset;
            if line[..at].matches('"').count() % 2 == 0 {
                cut = at;
                break;
            }
            search = at + 2;
        }
        out.push_str(&line[..cut]);
        out.push('\n');
    }
    out
}

/// `code` without inline test modules: each `#[cfg(test)]` directly followed by a `mod … {`
/// block is dropped up to its matching brace.
fn strip_test_modules(code: &str) -> String {
    let mut out = String::with_capacity(code.len());
    let mut rest = code;
    while let Some(at) = rest.find("#[cfg(test)]") {
        out.push_str(&rest[..at]);
        let after = &rest[at + "#[cfg(test)]".len()..];
        let item = after.trim_start();
        let is_module = item.starts_with("mod ") || item.starts_with("pub(crate) mod ");
        let open = item.find(['{', ';']);
        match open {
            Some(open) if is_module && item.as_bytes()[open] == b'{' => {
                let body = &item[open..];
                let end = matching_brace(body).map_or(body.len(), |end| end + 1);
                rest = &body[end..];
            }
            _ => {
                out.push_str("#[cfg(test)]");
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// The index of the brace that closes the one `text` starts with. Braces in strings count,
/// which the crate's balanced `format!` strings make harmless.
fn matching_brace(text: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (index, character) in text.char_indices() {
        match character {
            '{' => depth += 1,
            '}' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
    }
    None
}

/// The paths `code` names from the roots the rules care about (`crate`, `storage`,
/// `harnesses`), with `use` groups expanded: `use crate::{a::B, c};` names `crate::a::B` and
/// `crate::c`.
fn paths(code: &str) -> Vec<String> {
    const ROOTS: [&str; 4] = ["crate", "storage", "harnesses", "desktop_features"];
    let bytes = code.as_bytes();
    let mut out = Vec::new();
    for root in ROOTS {
        let needle = format!("{root}::");
        let mut search = 0;
        while let Some(offset) = code[search..].find(&needle) {
            let at = search + offset;
            search = at + needle.len();
            let preceded = at
                .checked_sub(1)
                .map(|before| bytes[before])
                .is_some_and(|before| is_ident(before) || before == b':');
            if !preceded {
                parse_tree(bytes, at, "", &mut out);
            }
        }
    }
    out
}

const fn is_ident(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

const fn skip_space(bytes: &[u8], mut at: usize) -> usize {
    while at < bytes.len() && bytes[at].is_ascii_whitespace() {
        at += 1;
    }
    at
}

/// Parses one use tree (or plain path) starting at `at` under `prefix`, pushing each full
/// path to `out`. Returns where it stopped.
fn parse_tree(bytes: &[u8], mut at: usize, prefix: &str, out: &mut Vec<String>) -> usize {
    let mut path = prefix.to_owned();
    loop {
        at = skip_space(bytes, at);
        if bytes.get(at) == Some(&b'{') {
            at += 1;
            loop {
                at = skip_space(bytes, at);
                match bytes.get(at) {
                    None => return at,
                    Some(b'}') => return at + 1,
                    Some(b',') => at += 1,
                    Some(_) => {
                        let before = at;
                        at = parse_tree(bytes, at, &path, out);
                        at = skip_alias(bytes, at);
                        if at == before {
                            at += 1;
                        }
                    }
                }
            }
        }
        let start = at;
        while at < bytes.len() && (is_ident(bytes[at]) || bytes[at] == b'*') {
            at += 1;
        }
        let segment = std::str::from_utf8(&bytes[start..at]).unwrap_or_default();
        if segment.is_empty() || segment == "self" {
            if !path.is_empty() {
                out.push(path);
            }
            return at;
        }
        if !path.is_empty() {
            path.push_str("::");
        }
        path.push_str(segment);
        if bytes[at..].starts_with(b"::") {
            at += 2;
        } else {
            out.push(path);
            return at;
        }
    }
}

/// Skips ` as Name` after a use-tree leaf.
fn skip_alias(bytes: &[u8], at: usize) -> usize {
    let after = skip_space(bytes, at);
    if bytes[after..].starts_with(b"as")
        && bytes.get(after + 2).is_some_and(u8::is_ascii_whitespace)
    {
        let mut end = skip_space(bytes, after + 2);
        while end < bytes.len() && is_ident(bytes[end]) {
            end += 1;
        }
        return end;
    }
    at
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{
        Key, compare, crate_violations, desktop_violations, paths, pruned, strip_comments,
        strip_test_modules,
    };

    #[test]
    fn use_groups_expand_to_full_paths() {
        let code = "use crate::{\n    application::navigation::Route,\n    presentation::{routes::settings, shell as s},\n};\nlet x = harnesses::spec::Spec::new();\nlet y = super::harnesses::z;";
        assert_eq!(
            paths(code),
            [
                "crate::application::navigation::Route",
                "crate::presentation::routes::settings",
                "crate::presentation::shell",
                "harnesses::spec::Spec::new",
            ]
        );
    }

    #[test]
    fn comments_and_test_modules_are_ignored() {
        let code = strip_comments(
            "/// crate::presentation::x\nlet a = \"https://x\"; // crate::presentation\n",
        );
        assert!(paths(&code).is_empty());
        let code = "fn a() {}\n#[cfg(test)]\nmod tests {\n    use crate::presentation::x;\n    fn b() { let _ = format!(\"{}\", 1); }\n}\nuse crate::presentation::y;";
        assert_eq!(paths(&strip_test_modules(code)), ["crate::presentation::y"]);
    }

    #[test]
    fn a_planted_presentation_import_in_infrastructure_fails() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let infrastructure = temp.path().join("infrastructure");
        std::fs::create_dir_all(&infrastructure)?;
        std::fs::write(
            infrastructure.join("session.rs"),
            "use crate::presentation::shell::navigation::Route;\nuse desktop_app::x;\n",
        )?;
        let found = desktop_violations(temp.path())?;
        let key = Key {
            rule: "infrastructure-to-presentation".to_owned(),
            file: "apps/desktop/src/infrastructure/session.rs".to_owned(),
            target: "crate::presentation".to_owned(),
        };
        assert_eq!(found, BTreeMap::from([(key.clone(), 1)]));
        let report = compare(&found, &BTreeMap::new());
        assert_eq!(report.new.len(), 1);
        let report = compare(&BTreeMap::new(), &BTreeMap::from([(key.clone(), 1)]));
        assert_eq!(report.stale.len(), 1);
        assert!(pruned(&BTreeMap::new(), &BTreeMap::from([(key, 1)])).is_empty());
        Ok(())
    }

    #[test]
    fn core_crates_may_not_depend_outward_or_on_gpui() -> anyhow::Result<()> {
        let metadata = serde_json::json!({ "packages": [
            { "name": "domain", "dependencies": [] },
            { "name": "engine", "dependencies": [{ "name": "domain" }, { "name": "gpui" }] },
            { "name": "harnesses", "dependencies": [{ "name": "engine" }] },
            { "name": "storage", "dependencies": [{ "name": "harnesses" }, { "name": "serde" }] },
            { "name": "eval-runner", "dependencies": [{ "name": "harnesses" }, { "name": "storage" }] },
            { "name": "runtime", "dependencies": [{ "name": "eval-runner" }, { "name": "library-backend" }] },
            { "name": "desktop-ui", "dependencies": [{ "name": "gpui" }] },
            { "name": "desktop-app", "dependencies": [{ "name": "runtime" }, { "name": "gpui" }, { "name": "desktop-ui" }, { "name": "eval-runner" }] },
            { "name": "desktop-features", "dependencies": [{ "name": "desktop-app" }, { "name": "storage", "kind": "dev" }] },
            { "name": "kitling", "dependencies": [{ "name": "storage" }] },
        ]});
        let found = crate_violations(&metadata)?;
        let targets: Vec<(&str, &str)> = found
            .keys()
            .map(|key| (key.file.as_str(), key.target.as_str()))
            .collect();
        assert_eq!(
            targets,
            [
                ("crates/desktop-app/Cargo.toml", "desktop-ui"),
                ("crates/desktop-app/Cargo.toml", "eval-runner"),
                ("crates/engine/Cargo.toml", "gpui"),
                ("crates/eval-runner/Cargo.toml", "storage"),
                ("crates/storage/Cargo.toml", "harnesses"),
            ]
        );
        Ok(())
    }
}
