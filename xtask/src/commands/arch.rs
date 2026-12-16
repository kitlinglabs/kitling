//! `cargo xtask arch`: checks that dependencies point inward, as the layer rules in
//! `docs/internals/01-architecture.md` ("Crates and dependency direction") require.
//!
//! Three checks:
//!
//! - Workspace crates: from `cargo metadata`, each core crate depends only on the workspace
//!   crates its layer allows, and none depends on GPUI.
//! - The desktop crate: no layer under `apps/desktop/src` names a path in its "must not"
//!   column (`crate::presentation` from `application/` is a violation, and so on). The
//!   application layer may name `runtime`'s harness and storage value types, since `runtime`'s
//!   API is typed with them.
//! - Harness names: production code under `crates/*/src` and `apps/*/src` names no built-in
//!   harness (`HarnessId::Codex`) outside [`HARNESS_NAMING_EXEMPT`]; what a harness does
//!   belongs in its TOML spec.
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

pub const ALLOWLIST: &str = "xtask/arch-allowlist.toml";

const DESKTOP_SRC: &str = "apps/desktop/src";
const FEATURES_SRC: &str = "crates/desktop-features/src";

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
    // The desktop's presentation: routes, shell, feature views, and verify scenarios. Never
    // imports `storage`, `harnesses`, `library-backend`, or `eval-runner` directly.
    (
        "desktop-features",
        &[
            "domain",
            "engine",
            "protocol",
            "runtime",
            "desktop-app",
            "desktop-ui",
            "gpui-verify",
        ],
        Gpui::Allowed,
    ),
];

/// Whether a crate may depend on GPUI (any `gpui*` package).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Gpui {
    Allowed,
    Forbidden,
}

struct LayerRule {
    name: &'static str,
    /// The source folder, from the repository root, that `files` are relative to.
    root: &'static str,
    files: &'static [&'static str],
    /// Files it never covers, such as the composition root.
    exempt: &'static [&'static str],
    /// The paths those files must not name: `crate::presentation` also forbids every path
    /// below it.
    forbidden: &'static [&'static str],
    tests: bool,
}

const LAYER_RULES: &[LayerRule] = &[
    LayerRule {
        name: "infrastructure-to-presentation",
        root: DESKTOP_SRC,
        files: &["infrastructure/"],
        exempt: &[],
        forbidden: &["crate::presentation", "desktop_features"],
        tests: true,
    },
    // Discover is its own bounded context: it reads the open Library through
    // `shell::library_link`, never through the Library route's modules. Like every layer rule
    // it reads `crate::` paths only; a `super::` chain into `routes::library` is not caught.
    LayerRule {
        name: "discover-to-library",
        root: FEATURES_SRC,
        files: &["routes/discover/"],
        exempt: &[],
        forbidden: &["crate::routes::library"],
        tests: false,
    },
];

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

pub fn run(options: &Options) -> Result<()> {
    let root = repo_root()?;
    let mut found = crate_violations(&cargo_metadata(&root)?)?;
    found.extend(layer_violations(&root)?);
    found.extend(harness_naming(&root)?);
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
                "architecture check failed: {} new, {} stale (see docs/internals/01-architecture.md)",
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
        "# Known violations of the layer rules in docs/internals/01-architecture.md, checked by\n\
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

/// The rule a production file breaks by naming a built-in harness (`HarnessId::Codex`): what a
/// harness does belongs in its TOML spec (docs/internals/03-delivery-and-harnesses.md), so a new
/// harness is a spec file, not code in many places.
const HARNESS_NAMING_RULE: &str = "harness-named-in-code";
const HARNESS_NAMING_TARGET: &str = "a built-in HarnessId";

/// Files that name built-in harnesses by design, and why.
const HARNESS_NAMING_EXEMPT: &[(&str, &str)] = &[
    (
        "crates/domain/src/delivery/harness.rs",
        "defines the built-in harness ids",
    ),
    (
        "crates/harnesses/src/spec/mod.rs",
        "registers each built-in spec under its id",
    ),
    (
        "crates/engine/src/delivery/harness_catalog.rs",
        "a persisted bit per harness, which must never move",
    ),
    (
        "crates/desktop-features/src/features/harness_icons.rs",
        "each harness's icon is an asset",
    ),
];

/// Built-in harness ids named in production code under `crates/*/src` and `apps/*/src`, per
/// file, outside test files, test modules, and [`HARNESS_NAMING_EXEMPT`].
fn harness_naming(root: &Path) -> Result<BTreeMap<Key, usize>> {
    let variants: Vec<String> = domain::harness::HarnessId::BUILT_IN
        .iter()
        .map(|id| format!("HarnessId::{id:?}"))
        .collect();
    let mut files = Vec::new();
    for parent in ["crates", "apps"] {
        let parent = root.join(parent);
        if !parent.is_dir() {
            continue;
        }
        for entry in
            fs::read_dir(&parent).with_context(|| format!("could not list {}", parent.display()))?
        {
            let src = entry?.path().join("src");
            if src.is_dir() {
                collect_rust_files(&src, &mut files)?;
            }
        }
    }
    files.sort();
    let mut found = BTreeMap::new();
    for path in files {
        let relative = path
            .strip_prefix(root)
            .context("source file outside the repository")?
            .to_string_lossy()
            .replace('\\', "/");
        if is_test_file(&relative)
            || HARNESS_NAMING_EXEMPT
                .iter()
                .any(|(exempt, _)| *exempt == relative)
        {
            continue;
        }
        let text = fs::read_to_string(&path)
            .with_context(|| format!("could not read {}", path.display()))?;
        let production = strip_test_modules(&strip_comments(&text));
        let count = variants
            .iter()
            .map(|variant| named(&production, variant))
            .sum::<usize>();
        if count > 0 {
            let key = Key {
                rule: HARNESS_NAMING_RULE.to_owned(),
                file: relative,
                target: HARNESS_NAMING_TARGET.to_owned(),
            };
            found.insert(key, count);
        }
    }
    Ok(found)
}

/// How many times `code` names `path` as a whole path (`HarnessId::Pi`, not `HarnessId::Pin`).
fn named(code: &str, path: &str) -> usize {
    let bytes = code.as_bytes();
    code.match_indices(path)
        .filter(|(at, _)| {
            let before = at.checked_sub(1).map(|before| bytes[before]);
            let after = bytes.get(at + path.len()).copied();
            !before.is_some_and(is_ident) && !after.is_some_and(is_ident)
        })
        .count()
}

/// Every [`LAYER_RULES`] violation under the repository at `repo`.
fn layer_violations(repo: &Path) -> Result<BTreeMap<Key, usize>> {
    let mut found = BTreeMap::new();
    for rule in LAYER_RULES {
        let src = repo.join(rule.root);
        if !src.is_dir() {
            continue;
        }
        let mut files = Vec::new();
        collect_rust_files(&src, &mut files)?;
        files.sort();
        for path in files {
            let relative = path
                .strip_prefix(&src)
                .context("source file outside the source directory")?
                .to_string_lossy()
                .replace('\\', "/");
            if !covers(rule, &relative) || (is_test_file(&relative) && !rule.tests) {
                continue;
            }
            let text = fs::read_to_string(&path)
                .with_context(|| format!("could not read {}", path.display()))?;
            let code = strip_comments(&text);
            let source = if rule.tests {
                code
            } else {
                strip_test_modules(&code)
            };
            for referenced in paths(&source) {
                if let Some(target) = rule
                    .forbidden
                    .iter()
                    .find(|forbidden| within(&referenced, forbidden))
                {
                    let key = Key {
                        rule: rule.name.to_owned(),
                        file: format!("{}/{relative}", rule.root),
                        target: (*target).to_owned(),
                    };
                    *found.entry(key).or_insert(0) += 1;
                }
            }
        }
    }
    Ok(found)
}

pub(super) fn collect_rust_files(dir: &Path, files: &mut Vec<PathBuf>) -> Result<()> {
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

fn is_test_file(relative: &str) -> bool {
    let name = relative.rsplit('/').next().unwrap_or(relative);
    name == "tests.rs"
        || name == "test_harness.rs"
        || name.ends_with("_tests.rs")
        || name.ends_with("test_support.rs")
        || relative.split('/').any(|part| part == "tests")
}

fn within(path: &str, prefix: &str) -> bool {
    path.strip_prefix(prefix)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with("::"))
}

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

/// `code` without its inline test modules: a `mod … { … }` under a `#[cfg(…)]` whose predicate
/// names `test` (`test`, `all(test, unix)`, `any(test, feature = "test-support")`).
fn strip_test_modules(code: &str) -> String {
    const CFG: &str = "#[cfg(";
    let mut out = String::with_capacity(code.len());
    let mut rest = code;
    while let Some(at) = rest.find(CFG) {
        out.push_str(&rest[..at]);
        let predicate_start = &rest[at + CFG.len()..];
        let Some(close) = closing_paren(predicate_start) else {
            out.push_str(&rest[at..]);
            return out;
        };
        let attribute_end = at + CFG.len() + close + ")]".len();
        let attribute = &rest[at..attribute_end.min(rest.len())];
        let after = &rest[attribute_end.min(rest.len())..];
        let item = after.trim_start();
        let is_module = item.starts_with("mod ")
            || item.starts_with("pub mod ")
            || item.starts_with("pub(crate) mod ");
        let open = item.find(['{', ';']);
        match open {
            Some(open)
                if is_module
                    && item.as_bytes()[open] == b'{'
                    && names_test(&predicate_start[..close]) =>
            {
                let body = &item[open..];
                let end = matching_brace(body).map_or(body.len(), |end| end + 1);
                rest = &body[end..];
            }
            _ => {
                out.push_str(attribute);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// The index of the `)` closing a `cfg(` predicate that starts at `text`.
fn closing_paren(text: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (index, character) in text.char_indices() {
        match character {
            '(' => depth += 1,
            ')' if depth == 0 => return Some(index),
            ')' => depth -= 1,
            _ => {}
        }
    }
    None
}

/// Whether a `cfg` predicate names `test` itself, not only inside a string such as
/// `feature = "test-support"` or under `not(...)`, which is the production build.
fn names_test(predicate: &str) -> bool {
    let mut in_string = false;
    let mut word = String::new();
    // For each open parenthesis, whether it opened `not(`.
    let mut negated = Vec::new();
    for character in predicate.chars().chain([' ']) {
        if character == '"' {
            in_string = !in_string;
            word.clear();
        } else if !in_string && (character.is_ascii_alphanumeric() || character == '_') {
            word.push(character);
        } else {
            if word == "test" && !negated.contains(&true) {
                return true;
            }
            match character {
                '(' if !in_string => negated.push(word == "not"),
                ')' if !in_string => {
                    negated.pop();
                }
                _ => {}
            }
            word.clear();
        }
    }
    false
}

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
        HARNESS_NAMING_RULE, HARNESS_NAMING_TARGET, Key, compare, crate_violations, harness_naming,
        layer_violations, paths, pruned, strip_comments, strip_test_modules,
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

    /// A test module under any `cfg` naming `test` is stripped; one gated only on a feature whose
    /// name contains "test" is production code and stays.
    #[test]
    fn test_modules_under_compound_cfgs_are_ignored() {
        let code = "#[cfg(all(test, unix))]\nmod tests { use crate::presentation::a; }\n\
             #[cfg(any(test, feature = \"test-support\"))]\npub mod support { use crate::presentation::b; }\n\
             #[cfg(feature = \"test-support\")]\nmod hooks { use crate::presentation::c; }\n\
             #[cfg(not(test))]\nmod real { use crate::presentation::d; }\n\
             #[cfg(all(unix, not(any(test, miri))))]\nmod native { use crate::presentation::e; }\n";
        assert_eq!(
            paths(&strip_test_modules(code)),
            [
                "crate::presentation::c",
                "crate::presentation::d",
                "crate::presentation::e"
            ]
        );
    }

    /// A production file naming a built-in harness is counted per file; test files, test
    /// modules, exempt files and longer names that only start the same are not.
    #[test]
    fn a_planted_harness_name_in_production_code_fails() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let src = temp.path().join("crates/runtime/src");
        std::fs::create_dir_all(&src)?;
        std::fs::write(
            src.join("delivery.rs"),
            "fn f(id: HarnessId) -> bool { id == HarnessId::Codex || id == HarnessId::Pi }\n\
             const P: &str = \"HarnessId::Kiro\"; // HarnessId::Cline\n\
             fn g() { let _ = HarnessId::Pin; }\n\
             #[cfg(all(test, unix))]\nmod tests { fn t() { let _ = HarnessId::Codex; } }\n",
        )?;
        std::fs::write(src.join("delivery_tests.rs"), "let _ = HarnessId::Codex;\n")?;
        let exempt = temp.path().join("crates/domain/src/delivery");
        std::fs::create_dir_all(&exempt)?;
        std::fs::write(
            exempt.join("harness.rs"),
            "Self::Codex; HarnessId::Codex;\n",
        )?;

        let found = harness_naming(temp.path())?;

        let key = Key {
            rule: HARNESS_NAMING_RULE.to_owned(),
            file: "crates/runtime/src/delivery.rs".to_owned(),
            target: HARNESS_NAMING_TARGET.to_owned(),
        };
        // The string literal still names it; only comments, tests and exempt files are skipped.
        assert_eq!(found, BTreeMap::from([(key.clone(), 3)]));
        let report = compare(&found, &BTreeMap::from([(key, 2)]));
        assert_eq!(report.new.len(), 1, "one more than allowed fails");
        Ok(())
    }

    #[test]
    fn a_planted_presentation_import_in_infrastructure_fails() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let infrastructure = temp.path().join("apps/desktop/src/infrastructure");
        std::fs::create_dir_all(&infrastructure)?;
        std::fs::write(
            infrastructure.join("session.rs"),
            "use crate::presentation::shell::navigation::Route;\nuse desktop_app::x;\n",
        )?;
        let found = layer_violations(temp.path())?;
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

    /// Discover's production code may not name the Library route's modules; its tests may set
    /// up a Library session.
    #[test]
    fn discover_may_not_import_the_library_route_outside_tests() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let discover = temp
            .path()
            .join("crates/desktop-features/src/routes/discover");
        std::fs::create_dir_all(&discover)?;
        std::fs::write(
            discover.join("flow.rs"),
            "use crate::routes::library::library_route::LibraryRoute;\nuse crate::shell::x;\n\
             #[cfg(test)]\nmod tests {\n    use crate::routes::library::y;\n}\n",
        )?;
        std::fs::write(
            discover.join("flow_tests.rs"),
            "use crate::routes::library::library_session_controller::LibrarySessionController;\n",
        )?;
        let found = layer_violations(temp.path())?;
        let key = Key {
            rule: "discover-to-library".to_owned(),
            file: "crates/desktop-features/src/routes/discover/flow.rs".to_owned(),
            target: "crate::routes::library".to_owned(),
        };
        assert_eq!(found, BTreeMap::from([(key, 1)]));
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
