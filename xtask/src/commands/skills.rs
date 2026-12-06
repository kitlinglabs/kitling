//! `cargo xtask skills`: checks that the agent skills in `.claude/skills` still describe this
//! repository. It is a `cargo xtask verify` gate, so every agent tool runs it, whatever hooks
//! that tool supports.
//!
//! Three checks, over each skill's `SKILL.md` and the reference files it wrote itself (every
//! `references/*.md`; a copied upstream guide in `references/upstream/` is not Kitling's text):
//!
//! - Pinned copy: a skill holding `references/upstream/REVISION` copied an upstream guide at
//!   that revision, which must be the `gpui-component` rev the root `Cargo.toml` pins. A bump
//!   that skipped `scripts/sync-upstream.sh` fails here.
//! - Paths: an inline code span whose first segment is a top-level entry of the repository
//!   (`crates/…`, `patches/…`), or the skill's own `references/` or `scripts/`, names a file or
//!   directory that exists. Spans with a placeholder (`<run-id>`, `*`) and generated `target/`
//!   paths are prose, not references.
//! - Rust items: a path into a crate whose source is in this repository (`desktop_ui::…`,
//!   `gpui_component::…`, `gpui_base::…`, `gpui::…`) names, segment by segment, items that crate
//!   defines or re-exports, so a rename or removal fails.

use std::{
    collections::{BTreeSet, HashMap},
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use regex::Regex;

use super::{EXIT_REGRESSION, failure};
use crate::support::fs::repo_root;

const SKILLS_DIR: &str = ".claude/skills";
const UPSTREAM_DIR: &str = "references/upstream";
const PINNED_DEPENDENCY: &str = "gpui-component";

/// The crates whose source is in the repository, by the name Rust code uses for them.
const CRATE_SOURCES: &[(&str, &str)] = &[
    ("desktop_ui", "crates/desktop-ui/src"),
    (
        "gpui_component",
        "patches/gpui-component/gpui-component/src",
    ),
    ("gpui_base", "patches/gpui-component/gpui-base/src"),
    ("gpui", "patches/gpui-pre/gpui-pre/src"),
];

struct Patterns {
    inline_code: Regex,
    fenced_block: Regex,
    rust_path: Regex,
    definition: Regex,
    use_item: Regex,
    ident: Regex,
}

impl Patterns {
    fn new() -> Result<Self> {
        Ok(Self {
            inline_code: Regex::new(r"`([^`\n]+)`")?,
            fenced_block: Regex::new(r"(?s)```.*?```")?,
            rust_path: Regex::new(
                r"\b(desktop_ui|gpui_component|gpui_base|gpui)((?:::(?:[A-Za-z_]\w*|\{[^}]*\}))+)",
            )?,
            definition: Regex::new(
                r"\b(?:fn|struct|enum|trait|mod|type|const|static|union)\s+([A-Za-z_]\w*)|macro_rules!\s*([A-Za-z_]\w*)",
            )?,
            use_item: Regex::new(r"(?s)\buse\s+([^;]*);")?,
            ident: Regex::new(r"[A-Za-z_]\w*")?,
        })
    }

    /// The inline code spans outside fenced blocks that name a repository or skill path.
    fn referenced_paths<'a>(&self, text: &'a str, top_level: &BTreeSet<String>) -> Vec<&'a str> {
        let mut outside = Vec::new();
        let mut last = 0;
        for fence in self.fenced_block.find_iter(text) {
            outside.push(&text[last..fence.start()]);
            last = fence.end();
        }
        outside.push(&text[last..]);
        outside
            .into_iter()
            .flat_map(|part| self.inline_code.captures_iter(part))
            .filter_map(|capture| capture.get(1).map(|span| span.as_str()))
            .filter(|span| is_reference(span, top_level))
            .collect()
    }

    /// Every Rust path into a crate in [`CRATE_SOURCES`], fenced code included, with each
    /// `{a, b}` group expanded into one path per member.
    fn rust_paths(&self, text: &str) -> BTreeSet<Vec<String>> {
        let mut paths = BTreeSet::new();
        for capture in self.rust_path.captures_iter(text) {
            let mut prefixes = vec![vec![capture[1].to_owned()]];
            for segment in capture[2].split("::").filter(|segment| !segment.is_empty()) {
                if let Some(group) = segment.strip_prefix('{') {
                    let members: Vec<&str> = group
                        .trim_end_matches('}')
                        .split(',')
                        .filter_map(|member| self.ident.find(member).map(|ident| ident.as_str()))
                        .collect();
                    prefixes = prefixes
                        .iter()
                        .flat_map(|prefix| {
                            members.iter().map(move |member| {
                                let mut path = prefix.clone();
                                path.push((*member).to_owned());
                                path
                            })
                        })
                        .collect();
                } else {
                    for prefix in &mut prefixes {
                        prefix.push(segment.to_owned());
                    }
                }
            }
            paths.extend(prefixes.into_iter().filter(|path| path.len() > 1));
        }
        paths
    }

    /// Item names `code` defines (functions, types, traits, modules, constants, macros) and the
    /// names its `use` items bring in, re-exports included.
    fn source_names(&self, code: &str) -> BTreeSet<String> {
        let mut names: BTreeSet<String> = self
            .definition
            .captures_iter(code)
            .filter_map(|capture| capture.get(1).or_else(|| capture.get(2)))
            .map(|name| name.as_str().to_owned())
            .collect();
        for item in self.use_item.captures_iter(code) {
            names.extend(
                self.ident
                    .find_iter(&item[1])
                    .map(|ident| ident.as_str().to_owned()),
            );
        }
        names
    }
}

pub fn run() -> Result<()> {
    let root = repo_root()?;
    let problems = check(&root)?;
    if problems.is_empty() {
        println!("skills: every skill matches the repository");
        return Ok(());
    }
    Err(failure(
        EXIT_REGRESSION,
        format!(
            "skills: {} problem(s):\n{}\nAfter a gpui-component bump, run \
             `.claude/skills/kitling-gpui/scripts/sync-upstream.sh`; otherwise update the skill \
             text to the code as it is now.",
            problems.len(),
            problems
                .iter()
                .map(|problem| format!("  {problem}"))
                .collect::<Vec<_>>()
                .join("\n")
        ),
    ))
}

fn check(root: &Path) -> Result<Vec<String>> {
    let patterns = Patterns::new()?;
    let mut crates = CrateIndex::new(root, &patterns);
    let top_level = top_level_entries(root)?;
    let mut problems = Vec::new();
    for skill in skill_dirs(&root.join(SKILLS_DIR))? {
        let name = skill
            .file_name()
            .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
        if let Some(problem) = check_pinned_copy(root, &skill)? {
            problems.push(format!("{name}: {problem}"));
        }
        for file in authored_files(&skill)? {
            let text = fs::read_to_string(&file)
                .with_context(|| format!("could not read {}", file.display()))?;
            let shown = file
                .strip_prefix(root)
                .unwrap_or(&file)
                .display()
                .to_string();
            for span in patterns.referenced_paths(&text, &top_level) {
                let base = if span.starts_with("references/") || span.starts_with("scripts/") {
                    &skill
                } else {
                    root
                };
                if !base.join(span.trim_end_matches('/')).exists() {
                    problems.push(format!("{shown}: `{span}` does not exist"));
                }
            }
            for path in patterns.rust_paths(&text) {
                if let Some(missing) = crates.first_missing(&path)? {
                    problems.push(format!(
                        "{shown}: `{}` names `{missing}`, which `{}` does not define",
                        path.join("::"),
                        path[0]
                    ));
                }
            }
        }
    }
    Ok(problems)
}

fn check_pinned_copy(root: &Path, skill: &Path) -> Result<Option<String>> {
    let revision_file = skill.join(UPSTREAM_DIR).join("REVISION");
    if !revision_file.exists() {
        return Ok(None);
    }
    let copied = fs::read_to_string(&revision_file)
        .with_context(|| format!("could not read {}", revision_file.display()))?;
    let manifest =
        fs::read_to_string(root.join("Cargo.toml")).context("could not read Cargo.toml")?;
    let pinned = pinned_rev(&manifest)
        .with_context(|| format!("Cargo.toml has no git `rev` for {PINNED_DEPENDENCY}"))?;
    let copied = copied.trim();
    Ok((copied != pinned).then(|| {
        format!(
            "{UPSTREAM_DIR} is from {copied}, but Cargo.toml pins {PINNED_DEPENDENCY} at {pinned}"
        )
    }))
}

fn pinned_rev(manifest: &str) -> Option<String> {
    let manifest: toml::Table = manifest.parse().ok()?;
    manifest
        .get("workspace")?
        .get("dependencies")?
        .get(PINNED_DEPENDENCY)?
        .get("rev")?
        .as_str()
        .map(str::to_owned)
}

fn skill_dirs(skills: &Path) -> Result<Vec<PathBuf>> {
    let mut dirs: Vec<PathBuf> = fs::read_dir(skills)
        .with_context(|| format!("could not read {}", skills.display()))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.join("SKILL.md").is_file())
        .collect();
    dirs.sort();
    Ok(dirs)
}

/// `SKILL.md` and every `references/*.md` beside it, not the copied `references/upstream/`.
fn authored_files(skill: &Path) -> Result<Vec<PathBuf>> {
    let mut files = vec![skill.join("SKILL.md")];
    let references = skill.join("references");
    if references.is_dir() {
        let mut found: Vec<PathBuf> = fs::read_dir(&references)
            .with_context(|| format!("could not read {}", references.display()))?
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.is_file() && path.extension().is_some_and(|ext| ext == "md"))
            .collect();
        found.sort();
        files.extend(found);
    }
    Ok(files)
}

fn top_level_entries(root: &Path) -> Result<BTreeSet<String>> {
    Ok(fs::read_dir(root)
        .with_context(|| format!("could not read {}", root.display()))?
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name != "target")
        .collect())
}

fn is_reference(span: &str, top_level: &BTreeSet<String>) -> bool {
    if span.contains(|c: char| c.is_whitespace() || matches!(c, '<' | '*' | '{' | '$'))
        || span.contains("::")
    {
        return false;
    }
    let Some((first, _)) = span.split_once('/') else {
        return false;
    };
    matches!(first, "references" | "scripts") || top_level.contains(first)
}

/// The names each repository crate defines or re-exports, read once per crate on first use.
struct CrateIndex<'a> {
    root: &'a Path,
    patterns: &'a Patterns,
    names: HashMap<&'static str, BTreeSet<String>>,
}

impl<'a> CrateIndex<'a> {
    fn new(root: &'a Path, patterns: &'a Patterns) -> Self {
        Self {
            root,
            patterns,
            names: HashMap::new(),
        }
    }

    /// The first segment after the crate name that the crate neither defines nor re-exports.
    fn first_missing(&mut self, path: &[String]) -> Result<Option<String>> {
        let Some(&(krate, source)) = CRATE_SOURCES.iter().find(|(name, _)| *name == path[0]) else {
            return Ok(None);
        };
        if !self.names.contains_key(krate) {
            let names = self.crate_names(&self.root.join(source))?;
            self.names.insert(krate, names);
        }
        let names = &self.names[krate];
        Ok(path[1..]
            .iter()
            .find(|segment| !names.contains(segment.as_str()))
            .cloned())
    }

    /// Every name [`Patterns::source_names`] finds under `source`, plus its module file and
    /// directory names.
    fn crate_names(&self, source: &Path) -> Result<BTreeSet<String>> {
        let mut names = BTreeSet::new();
        let mut pending = vec![source.to_path_buf()];
        while let Some(dir) = pending.pop() {
            for entry in
                fs::read_dir(&dir).with_context(|| format!("could not read {}", dir.display()))?
            {
                let path = entry?.path();
                if path.is_dir() {
                    if let Some(name) = path.file_name() {
                        names.insert(name.to_string_lossy().into_owned());
                    }
                    pending.push(path);
                } else if path.extension().is_some_and(|ext| ext == "rs") {
                    if let Some(stem) = path.file_stem() {
                        names.insert(stem.to_string_lossy().into_owned());
                    }
                    let code = fs::read_to_string(&path)
                        .with_context(|| format!("could not read {}", path.display()))?;
                    names.extend(self.patterns.source_names(&code));
                }
            }
        }
        Ok(names)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rust_paths_expand_groups_and_skip_other_crates() -> Result<()> {
        let text = "Use `gpui_base::test_support::{find, find_all}` and `gpui_kit::open_window`;\n\
                    ```rust\ngpui_component::Root::new(view, window, cx)\n```";
        let paths: Vec<String> = Patterns::new()?
            .rust_paths(text)
            .iter()
            .map(|path| path.join("::"))
            .collect();
        assert_eq!(
            paths,
            [
                "gpui_base::test_support::find",
                "gpui_base::test_support::find_all",
                "gpui_component::Root::new",
            ]
        );
        Ok(())
    }

    #[test]
    fn only_repository_and_skill_paths_are_references() -> Result<()> {
        let top_level = BTreeSet::from(["crates".to_owned(), "docs".to_owned()]);
        let text = "`crates/desktop-ui/README.md`, `references/kitling-mapping.md`, \
                    `scripts/sync-upstream.sh`, `shell/`, `target/verify/last-pass`, \
                    `crates/desktop-features/src/routes/<route>/`, `patches/*/README.md`, \
                    `gpui::prelude::FluentBuilder`\n```sh\ncat `docs/missing.md`\n```";
        assert_eq!(
            Patterns::new()?.referenced_paths(text, &top_level),
            [
                "crates/desktop-ui/README.md",
                "references/kitling-mapping.md",
                "scripts/sync-upstream.sh",
            ]
        );
        Ok(())
    }

    #[test]
    fn source_names_cover_definitions_macros_and_reexports() -> Result<()> {
        let code = "pub fn rendered_node() {}\nmacro_rules! actions { () => {} }\n\
                    pub use gpui_macros::{\n    Action,\n    test,\n};";
        let names = Patterns::new()?.source_names(code);
        for name in ["rendered_node", "actions", "Action", "test"] {
            assert!(names.contains(name), "{name} missing from {names:?}");
        }
        Ok(())
    }
}
