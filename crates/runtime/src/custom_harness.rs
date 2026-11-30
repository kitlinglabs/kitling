//! The harnesses a person adds in Settings › Harnesses › Add a harness
//! (docs/library-control-plan.md, Phase 6): an app that reads skills from a folder of
//! `SKILL.md` folders.
//!
//! Each is a skills-only `custom:<slug>` spec saved as `harnesses/<slug>.toml` in Kitling's
//! support folder. The text is read back through the same parser and validator as every spec
//! (`HarnessSpec::from_toml`) before it is written, so a saved file always loads. The Harness
//! registry reads the folder once, at launch: a harness added, changed or removed here takes
//! effect when Kitling restarts.
//!
//! The spec's `config` root is the skills folder's parent, so the harness is on this Mac once
//! that folder exists (`~/.hermes` for `~/.hermes/skills`), and Kitling makes the skills folder
//! itself when it sends the first skill.

use std::fmt::Write as _;
use std::path::{Component, Path, PathBuf};

use domain::harness::{CUSTOM_HARNESS_PREFIX, HarnessId};
use harnesses::inventory::HarnessEnvironment;
use harnesses::spec::HarnessSpec;

/// The folder, in Kitling's support folder, that holds the person's own harness specs.
pub const SPEC_DIRECTORY: &str = "harnesses";

/// Longest slug a name becomes, so `custom:<slug>` stays a valid Harness id.
const MAX_SLUG_CHARS: usize = 40;

/// The first line of every spec this module writes; a spec without it was written by hand and
/// is never rewritten here.
const MARKER: &str = "# Added in Kitling: Settings › Harnesses › Add a harness. Skills only.";

/// This Mac's folder of the person's own harness specs, the one the registry loads at launch.
#[must_use]
pub fn spec_directory() -> Option<PathBuf> {
    crate::preferences::support_directory().map(|directory| directory.join(SPEC_DIRECTORY))
}

/// What the person typed in the sheet, as typed.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HarnessDraft {
    pub name: String,
    /// `~/…` or an absolute path.
    pub skills_folder: String,
    /// Relative to a Project's folder; empty: the app reads no Project folder.
    pub project_folder: String,
}

/// One spec this module wrote, in the harnesses folder.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CustomHarness {
    pub harness: HarnessId,
    pub file: PathBuf,
    /// As saved: what the sheet opens with to edit it.
    pub draft: HarnessDraft,
}

impl CustomHarness {
    /// `harnesses/<slug>.toml`, as the sheet's footer says it.
    #[must_use]
    pub fn saved_as(&self) -> String {
        self.file.file_name().map_or_else(String::new, |name| {
            format!("{SPEC_DIRECTORY}/{}", name.to_string_lossy())
        })
    }
}

/// What the skills folder field holds.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FolderCheck {
    /// A folder holding this many skill folders (each with a `SKILL.md`).
    Found(usize),
    /// Nothing there yet.
    Missing,
    /// Another harness reads or writes it, so this app already gets those skills.
    Taken { owner: String },
    /// Empty, relative, or not inside the home folder (the home folder itself included).
    OutsideHome,
    /// Something there Kitling can't list as a folder.
    Unreadable,
}

impl FolderCheck {
    /// Whether saving with this folder is refused.
    #[must_use]
    pub const fn refuses(&self) -> bool {
        matches!(
            self,
            Self::Taken { .. } | Self::OutsideHome | Self::Unreadable
        )
    }
}

/// Why a field keeps the harness from being saved.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DraftProblems {
    pub name: Option<NameProblem>,
    pub folder: Option<FolderCheck>,
    pub project_folder: bool,
}

impl DraftProblems {
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.name.is_none() && self.folder.is_none() && !self.project_folder
    }
}

/// What is wrong with the name.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NameProblem {
    /// Nothing typed, or nothing a file name can be made from.
    Missing,
    /// Another of the person's harnesses has this file name already.
    Taken,
}

/// Why saving failed.
#[derive(Debug, thiserror::Error)]
pub enum SaveError {
    #[error("the harness can't be saved as typed")]
    Draft(DraftProblems),
    #[error("Kitling can't use this folder: {0}")]
    Spec(String),
    #[error("couldn't write {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

/// The slug a name becomes: lowercase ASCII letters and digits, every other run of characters
/// one `-`, at most 40 characters. `None` when the name has no letter or digit.
#[must_use]
pub fn slug(name: &str) -> Option<String> {
    let mut slug = String::new();
    for character in name.chars() {
        if character.is_ascii_alphanumeric() {
            if slug.len() == MAX_SLUG_CHARS {
                break;
            }
            slug.push(character.to_ascii_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') && slug.len() < MAX_SLUG_CHARS {
            slug.push('-');
        }
    }
    let slug = slug.trim_end_matches('-').to_owned();
    (!slug.is_empty()).then_some(slug)
}

/// `harnesses/<slug>.toml` for a name, as the sheet's footer says it before it is saved.
#[must_use]
pub fn saved_as(name: &str) -> Option<String> {
    slug(name).map(|slug| format!("{SPEC_DIRECTORY}/{slug}.toml"))
}

/// The folder `text` names: `~/…` below `home`, or an absolute path, without `.` or `..`.
#[must_use]
pub fn expand(home: &Path, text: &str) -> Option<PathBuf> {
    let text = text.trim();
    let path = if text == "~" {
        home.to_path_buf()
    } else if let Some(rest) = text.strip_prefix("~/") {
        home.join(rest)
    } else if text.starts_with('/') {
        PathBuf::from(text)
    } else {
        return None;
    };
    path.components()
        .all(|component| matches!(component, Component::RootDir | Component::Normal(_)))
        .then_some(path)
}

/// `path` spelled from `~` when it is inside `home`.
#[must_use]
pub fn spelled(home: &Path, path: &Path) -> String {
    path.strip_prefix(home).map_or_else(
        |_| path.to_string_lossy().into_owned(),
        |rest| format!("~/{}", rest.to_string_lossy()),
    )
}

/// What the skills folder `text` holds.
///
/// For the harness being added (`editing`: `None`) or changed. `others` are the person's other
/// saved harnesses, loaded or waiting for a restart. Reads the folder, so run it off the
/// foreground.
#[must_use]
pub fn check_folder(
    home: &Path,
    text: &str,
    editing: Option<HarnessId>,
    others: &[CustomHarness],
) -> FolderCheck {
    let Some(folder) = expand(home, text).filter(|folder| inside_home(home, folder)) else {
        return FolderCheck::OutsideHome;
    };
    let environment = HarnessEnvironment::for_home(home);
    if let Some(owner) = harnesses::inventory::skill_folder_owner(&environment, &folder, editing) {
        return FolderCheck::Taken {
            owner: crate::harness_catalog::display_name(owner).to_owned(),
        };
    }
    if let Some(other) = others.iter().find(|other| {
        Some(other.harness) != editing
            && expand(home, &other.draft.skills_folder)
                .is_some_and(|theirs| folder.starts_with(&theirs) || theirs.starts_with(&folder))
    }) {
        return FolderCheck::Taken {
            owner: other.draft.name.clone(),
        };
    }
    count_skill_folders(&folder)
}

fn inside_home(home: &Path, folder: &Path) -> bool {
    folder.starts_with(home) && folder != home
}

fn count_skill_folders(folder: &Path) -> FolderCheck {
    let entries = match std::fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return FolderCheck::Missing;
        }
        Err(_) => return FolderCheck::Unreadable,
    };
    FolderCheck::Found(
        entries
            .filter_map(Result::ok)
            .filter(|entry| entry.path().join("SKILL.md").is_file())
            .count(),
    )
}

/// A Project folder as typed: empty, or a relative path of plain folder names.
fn project_folder(text: &str) -> Result<Option<String>, ()> {
    let text = text.trim().trim_end_matches('/');
    if text.is_empty() {
        return Ok(None);
    }
    let plain = Path::new(text)
        .components()
        .all(|component| matches!(component, Component::Normal(_)));
    if plain {
        Ok(Some(text.to_owned()))
    } else {
        Err(())
    }
}

/// Saves `draft` as a harness and returns it.
///
/// A new one goes in `directory` (`editing: None`); an edit goes over the spec of `editing`,
/// whose file name and id stay. `others` are the person's other saved harnesses.
///
/// # Errors
///
/// [`SaveError::Draft`] names each field that keeps it from being saved;
/// [`SaveError::Spec`] when the spec built from it doesn't validate; [`SaveError::Io`] when the
/// file can't be written.
pub fn save(
    directory: &Path,
    home: &Path,
    draft: &HarnessDraft,
    editing: Option<&CustomHarness>,
    others: &[CustomHarness],
) -> Result<CustomHarness, SaveError> {
    let mut problems = DraftProblems::default();
    let slug = editing.map_or_else(
        || slug(&draft.name),
        |editing| {
            editing
                .harness
                .wire_value()
                .strip_prefix(CUSTOM_HARNESS_PREFIX)
                .map(str::to_owned)
        },
    );
    let file = slug
        .as_ref()
        .map(|slug| directory.join(format!("{slug}.toml")));
    if draft.name.trim().is_empty() || slug.is_none() {
        problems.name = Some(NameProblem::Missing);
    } else if editing.is_none() && file.as_ref().is_some_and(|file| file.exists()) {
        problems.name = Some(NameProblem::Taken);
    }
    let editing_id = editing.map(|editing| editing.harness);
    let folder = check_folder(home, &draft.skills_folder, editing_id, others);
    if folder.refuses() {
        problems.folder = Some(folder);
    }
    let project = project_folder(&draft.project_folder);
    problems.project_folder = project.is_err();
    if !problems.is_empty() {
        return Err(SaveError::Draft(problems));
    }
    let (Some(slug), Some(file), Some(skills), Ok(project)) =
        (slug, file, expand(home, &draft.skills_folder), project)
    else {
        return Err(SaveError::Draft(problems));
    };
    let text = spec_text(&slug, draft.name.trim(), home, &skills, project.as_deref());
    HarnessSpec::from_toml(&text, &file.to_string_lossy())
        .map_err(|error| SaveError::Spec(error.to_string()))?;
    std::fs::create_dir_all(directory).map_err(|source| SaveError::Io {
        path: directory.to_path_buf(),
        source,
    })?;
    write_atomically(&file, &text)?;
    read(&file, &text).ok_or_else(|| SaveError::Spec("it didn't read back".to_owned()))
}

fn write_atomically(file: &Path, text: &str) -> Result<(), SaveError> {
    let temporary = file.with_extension("toml.saving");
    let io = |source| SaveError::Io {
        path: file.to_path_buf(),
        source,
    };
    std::fs::write(&temporary, text).map_err(io)?;
    std::fs::rename(&temporary, file).map_err(io)
}

/// Deletes the spec file of a harness this module wrote.
///
/// # Errors
///
/// When the file can't be removed; one already gone is not an error.
pub fn remove(harness: &CustomHarness) -> std::io::Result<()> {
    match std::fs::remove_file(&harness.file) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Every spec in `directory` this module wrote, in file-name order. Hand-written specs (no
/// marker line) and files that don't load are left out: Settings shows the latter as warnings.
#[must_use]
pub fn list(directory: &Path) -> Vec<CustomHarness> {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Vec::new();
    };
    let mut files = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "toml")
        })
        .collect::<Vec<_>>();
    files.sort();
    files
        .into_iter()
        .filter_map(|file| {
            let text = std::fs::read_to_string(&file).ok()?;
            read(&file, &text)
        })
        .collect()
}

/// The harness a spec file this module wrote describes.
fn read(file: &Path, text: &str) -> Option<CustomHarness> {
    if !text.starts_with(MARKER) {
        return None;
    }
    let spec = HarnessSpec::from_toml(text, &file.to_string_lossy()).ok()?;
    let harness = HarnessId::user_defined(&spec.id).ok()?;
    let root = spec
        .roots
        .get(harnesses::spec::PRIMARY_ROOT)?
        .default
        .first()?;
    let skill = spec.skill.as_ref()?;
    let folder = skill.paths.user.strip_suffix("/{slug}")?;
    let project_folder = skill
        .paths
        .project
        .as_deref()
        .and_then(|path| path.strip_suffix("/{slug}"))
        .unwrap_or_default()
        .to_owned();
    Some(CustomHarness {
        harness,
        file: file.to_path_buf(),
        draft: HarnessDraft {
            name: spec.name,
            skills_folder: format!("{root}/{folder}"),
            project_folder,
        },
    })
}

/// The spec text for a harness that reads `skills` (inside `home`) and, in each Project,
/// `project`.
fn spec_text(slug: &str, name: &str, home: &Path, skills: &Path, project: Option<&str>) -> String {
    let relative = skills.strip_prefix(home).unwrap_or(skills);
    let folder = relative
        .file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
    let root = relative
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map_or_else(
            || "~".to_owned(),
            |parent| format!("~/{}", parent.to_string_lossy()),
        );
    let mut text = String::new();
    let _ = writeln!(text, "{MARKER}");
    let _ = writeln!(
        text,
        "# Kitling sends your skills to {} and adds the skills it finds there to your Library.",
        spelled(home, skills)
    );
    let _ = writeln!(
        text,
        "id = {}",
        quoted(&format!("{CUSTOM_HARNESS_PREFIX}{slug}"))
    );
    let _ = writeln!(text, "name = {}", quoted(name));
    let _ = writeln!(text, "kinds = [\"skill\"]\n");
    let _ = writeln!(text, "[roots.config]\ndefault = [{}]\n", quoted(&root));
    let _ = writeln!(
        text,
        "[user]\ndiscover = [{{ root = \"config\" }}]\nwatch = [{{ root = \"config\" }}]\n\
         default_layout = \"user\"\n"
    );
    let _ = writeln!(
        text,
        "[[user.targets]]\nidentity = \"user\"\nroot = \"config\"\n"
    );
    match project {
        Some(project) => {
            let _ = writeln!(
                text,
                "[project]\nconfig_dirs = [{0}]\nremoval_roots = [{0}]\n\
                 layouts = [{{ layout = \"project\" }}]\n",
                quoted(project)
            );
        }
        None => {
            let _ = writeln!(
                text,
                "# It reads no folder inside a Project.\n[project]\nconfig_dirs = []\n\
                 removal_roots = []\nlayouts = []\n"
            );
        }
    }
    let _ = writeln!(
        text,
        "[layouts.user]\nskills = {}\ndirect_child_skills = true\n",
        quoted(&folder)
    );
    if let Some(project) = project {
        let _ = writeln!(
            text,
            "[layouts.project]\nskills = {}\ndirect_child_skills = true\n",
            quoted(project)
        );
    }
    let user = quoted(&format!("{folder}/{{slug}}"));
    match project {
        Some(project) => {
            let _ = writeln!(
                text,
                "[skill]\npaths = {{ user = {user}, project = {} }}",
                quoted(&format!("{project}/{{slug}}"))
            );
        }
        None => {
            let _ = writeln!(text, "[skill]\npaths = {{ user = {user} }}");
        }
    }
    text
}

/// A TOML basic string.
fn quoted(value: &str) -> String {
    let mut quoted = String::from('"');
    for character in value.chars() {
        match character {
            '"' => quoted.push_str("\\\""),
            '\\' => quoted.push_str("\\\\"),
            character if character.is_control() => {
                let _ = write!(quoted, "\\u{:04X}", u32::from(character));
            }
            character => quoted.push(character),
        }
    }
    quoted.push('"');
    quoted
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft(name: &str, folder: &str, project: &str) -> HarnessDraft {
        HarnessDraft {
            name: name.to_owned(),
            skills_folder: folder.to_owned(),
            project_folder: project.to_owned(),
        }
    }

    fn temporary() -> tempfile::TempDir {
        tempfile::tempdir().unwrap_or_else(|error| panic!("temporary folder: {error}"))
    }

    #[test]
    fn a_name_becomes_a_file_name_of_lowercase_words() {
        for (name, expected) in [
            ("Hermes", Some("hermes")),
            ("  My Agent 2 ", Some("my-agent-2")),
            ("Zed's AI!", Some("zed-s-ai")),
            ("日本", None),
            ("", None),
        ] {
            assert_eq!(slug(name).as_deref(), expected, "{name:?}");
        }
        assert_eq!(slug(&"a".repeat(60)).map(|slug| slug.len()), Some(40));
        assert_eq!(saved_as("Hermes").as_deref(), Some("harnesses/hermes.toml"));
    }

    #[test]
    fn the_folder_check_says_what_is_there() -> std::io::Result<()> {
        let home = temporary();
        let home = home.path();
        std::fs::create_dir_all(home.join(".hermes/skills/deploy"))?;
        std::fs::write(home.join(".hermes/skills/deploy/SKILL.md"), "# Deploy")?;
        std::fs::create_dir_all(home.join(".hermes/skills/notes"))?;
        std::fs::write(home.join(".hermes/skills/notes/SKILL.md"), "# Notes")?;
        std::fs::create_dir_all(home.join(".hermes/skills/empty"))?;
        let others = [CustomHarness {
            harness: HarnessId::user_defined("custom:zed")
                .unwrap_or_else(|error| panic!("{error:?}")),
            file: home.join("zed.toml"),
            draft: draft("Zed", "~/.zed/skills", ""),
        }];
        for (text, expected) in [
            ("~/.hermes/skills", FolderCheck::Found(2)),
            ("~/.hermes/other", FolderCheck::Missing),
            (
                "~/.agents/skills",
                FolderCheck::Taken {
                    owner: "Codex".to_owned(),
                },
            ),
            (
                "~/.zed/skills",
                FolderCheck::Taken {
                    owner: "Zed".to_owned(),
                },
            ),
            ("/etc/skills", FolderCheck::OutsideHome),
            ("~", FolderCheck::OutsideHome),
            ("skills", FolderCheck::OutsideHome),
            ("~/../skills", FolderCheck::OutsideHome),
            ("", FolderCheck::OutsideHome),
        ] {
            assert_eq!(check_folder(home, text, None, &others), expected, "{text}");
        }
        Ok(())
    }

    /// A saved harness is a spec the registry's loader accepts, with the folders as typed, and
    /// reads back as the same draft.
    #[test]
    fn a_saved_harness_loads_through_the_spec_loader() -> Result<(), Box<dyn std::error::Error>> {
        let home = temporary();
        let directory = temporary();
        let typed = draft("Hermes", "~/.hermes/skills", ".hermes/skills");

        let saved = save(directory.path(), home.path(), &typed, None, &[])?;

        assert_eq!(saved.file, directory.path().join("hermes.toml"));
        assert_eq!(saved.saved_as(), "harnesses/hermes.toml");
        assert_eq!(saved.draft, typed);
        let loaded = harnesses::spec::load_user_specs(directory.path());
        assert!(loaded.rejected.is_empty(), "{:?}", loaded.rejected);
        let [spec] = loaded.specs.as_slice() else {
            panic!("one spec: {:?}", loaded.specs);
        };
        assert_eq!(spec.id, "custom:hermes");
        assert_eq!(spec.name, "Hermes");
        assert_eq!(spec.kinds, [domain::resource::ResourceKind::Skill]);
        assert_eq!(list(directory.path()), [saved]);

        // With no Project folder, the spec declares none.
        let other = save(
            directory.path(),
            home.path(),
            &draft("Zed", "~/zed-skills", ""),
            None,
            &[],
        )?;
        let text = std::fs::read_to_string(&other.file)?;
        let spec = HarnessSpec::from_toml(&text, "zed")?;
        assert_eq!(spec.skill.map(|skill| skill.paths.project), Some(None));
        assert_eq!(spec.roots["config"].default, ["~"]);
        Ok(())
    }

    #[test]
    fn a_draft_is_refused_field_by_field() -> Result<(), Box<dyn std::error::Error>> {
        let home = temporary();
        let directory = temporary();
        let first = save(
            directory.path(),
            home.path(),
            &draft("Hermes", "~/.hermes/skills", ""),
            None,
            &[],
        )?;

        let refused = save(
            directory.path(),
            home.path(),
            &draft("Hermes", "~/.agents/skills", "../outside"),
            None,
            std::slice::from_ref(&first),
        );
        let Err(SaveError::Draft(problems)) = refused else {
            panic!("refused: {refused:?}");
        };
        assert_eq!(
            problems,
            DraftProblems {
                name: Some(NameProblem::Taken),
                folder: Some(FolderCheck::Taken {
                    owner: "Codex".to_owned()
                }),
                project_folder: true,
            }
        );
        let refused = save(
            directory.path(),
            home.path(),
            &draft(" ", "/tmp", ""),
            None,
            &[],
        );
        let Err(SaveError::Draft(problems)) = refused else {
            panic!("refused: {refused:?}");
        };
        assert_eq!(problems.name, Some(NameProblem::Missing));
        assert_eq!(problems.folder, Some(FolderCheck::OutsideHome));

        // Editing keeps the file and id, and the harness's own folder is not another's.
        let edited = save(
            directory.path(),
            home.path(),
            &draft("Hermes Agent", "~/.hermes/skills", ".hermes/skills"),
            Some(&first),
            std::slice::from_ref(&first),
        )?;
        assert_eq!((edited.harness, &edited.file), (first.harness, &first.file));
        assert_eq!(edited.draft.name, "Hermes Agent");
        remove(&edited)?;
        assert!(list(directory.path()).is_empty());
        Ok(())
    }

    #[test]
    fn hand_written_specs_are_not_listed() -> std::io::Result<()> {
        let directory = temporary();
        std::fs::write(
            directory.path().join("mine.toml"),
            "id = \"custom:mine\"\nname = \"Mine\"\n",
        )?;
        assert!(list(directory.path()).is_empty());
        Ok(())
    }
}
