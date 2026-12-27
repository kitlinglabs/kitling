//! Reading a folder into a Context: each text file becomes a note, or a file reference when the
//! folder belongs to a Project.

use std::io::Read as _;
use std::path::Path;

use domain::content_proposal::NoteChange;
use domain::identifiers::CanonicalRelativePath;
use domain::prompt_context::ContextDocument;
use domain::tokens::approximate_tokens;

pub const LARGE_IMPORT_TOKENS: u64 = 200_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SkipReason {
    Ignored,
    NotText,
    TooLarge,
    /// A name that cannot be a note path.
    BadName,
    Unreadable,
}

impl SkipReason {
    #[must_use]
    pub const fn describe(self) -> &'static str {
        match self {
            Self::Ignored => "hidden or ignored",
            Self::NotText => "not text",
            Self::TooLarge => "too large",
            Self::BadName => "unusable name",
            Self::Unreadable => "couldn't be read",
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct FolderImport {
    pub notes: Vec<NoteChange>,
    pub skipped: Vec<(String, SkipReason)>,
    pub ignored_count: usize,
    pub token_count: u64,
}

impl FolderImport {
    /// The note paths, for referencing the same files instead of copying them.
    #[must_use]
    pub fn paths(&self) -> Vec<String> {
        self.notes.iter().map(|note| note.path.clone()).collect()
    }
}

pub fn read_folder(folder: &Path) -> Result<FolderImport, std::io::Error> {
    if !folder.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("{} is not a folder", folder.display()),
        ));
    }
    let mut import = FolderImport::default();
    let walk = ignore::WalkBuilder::new(folder)
        .hidden(true)
        .git_ignore(true)
        .git_global(false)
        .git_exclude(false)
        .require_git(false)
        .parents(false)
        .sort_by_file_path(Ord::cmp)
        .build();
    let everything = count_files_without_filters(folder);
    let mut seen = 0;
    for entry in walk {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                let Some(path) = path_inside(&error, folder) else {
                    return Err(std::io::Error::other(error.to_string()));
                };
                import.skipped.push((path, SkipReason::Unreadable));
                continue;
            }
        };
        if !entry.file_type().is_some_and(|kind| kind.is_file()) {
            continue;
        }
        seen += 1;
        let Ok(relative) = entry.path().strip_prefix(folder) else {
            continue;
        };
        let Some(path) = relative.to_str().map(|path| path.replace('\\', "/")) else {
            import
                .skipped
                .push((relative.display().to_string(), SkipReason::BadName));
            continue;
        };
        if CanonicalRelativePath::try_new(path.clone()).is_err() {
            import.skipped.push((path, SkipReason::BadName));
            continue;
        }
        let bytes = match read_up_to_limit(entry.path()) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => {
                import.skipped.push((path, SkipReason::TooLarge));
                continue;
            }
            Err(_) => {
                import.skipped.push((path, SkipReason::Unreadable));
                continue;
            }
        };
        let Some(body) = String::from_utf8(bytes)
            .ok()
            .filter(|body| !body.contains('\0') && !body.is_empty())
        else {
            import.skipped.push((path, SkipReason::NotText));
            continue;
        };
        import.token_count = import.token_count.saturating_add(approximate_tokens(&body));
        import.notes.push(NoteChange {
            path,
            body,
            name: None,
        });
    }
    import.ignored_count = everything.saturating_sub(seen);
    Ok(import)
}

/// The file's bytes; `None` when it is larger than a note can be, which is known without
/// reading it.
fn read_up_to_limit(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    let limit = u64::try_from(ContextDocument::MAX_BODY_BYTES).unwrap_or(u64::MAX);
    let file = std::fs::File::open(path)?;
    if file.metadata()?.len() > limit {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1)).read_to_end(&mut bytes)?;
    Ok((bytes.len() <= ContextDocument::MAX_BODY_BYTES).then_some(bytes))
}

/// Where below `folder` a walk failed; `None` when `folder` itself could not be read.
fn path_inside(error: &ignore::Error, folder: &Path) -> Option<String> {
    match error {
        ignore::Error::WithDepth { err, .. } => path_inside(err, folder),
        ignore::Error::WithPath { path, .. } => path
            .strip_prefix(folder)
            .ok()
            .filter(|path| !path.as_os_str().is_empty())
            .map(|path| path.display().to_string()),
        _ => None,
    }
}

fn count_files_without_filters(folder: &Path) -> usize {
    ignore::WalkBuilder::new(folder)
        .standard_filters(false)
        .build()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_some_and(|kind| kind.is_file()))
        .count()
}

#[must_use]
pub fn relative_inside(root: &Path, folder: &Path) -> Option<String> {
    let root = root.canonicalize().ok()?;
    let folder = folder.canonicalize().ok()?;
    let relative = folder.strip_prefix(&root).ok()?;
    let relative = relative.to_str()?.replace('\\', "/");
    Some(relative)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_reads_its_text_files_and_reports_the_rest() -> Result<(), Box<dyn std::error::Error>>
    {
        let folder = tempfile::tempdir()?;
        let root = folder.path();
        std::fs::create_dir_all(root.join("guides"))?;
        std::fs::write(root.join("brief.md"), "Brief")?;
        std::fs::write(root.join("guides/voice.md"), "Warm and direct")?;
        std::fs::write(root.join("logo.png"), [0_u8, 159, 146, 150])?;
        std::fs::write(root.join(".secret"), "hidden")?;
        std::fs::write(root.join(".gitignore"), "build/\n")?;
        std::fs::create_dir_all(root.join("build"))?;
        std::fs::write(root.join("build/out.txt"), "generated")?;

        let import = read_folder(root)?;

        assert_eq!(import.paths(), ["brief.md", "guides/voice.md"]);
        assert_eq!(
            import.skipped,
            [("logo.png".to_owned(), SkipReason::NotText)]
        );
        assert_eq!(
            import.ignored_count, 3,
            ".secret, .gitignore, build/out.txt"
        );
        assert_eq!(
            import.token_count,
            approximate_tokens("Brief") + approximate_tokens("Warm and direct")
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn a_huge_or_unreadable_file_is_skipped_and_the_rest_imported()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::PermissionsExt as _;
        let folder = tempfile::tempdir()?;
        let root = folder.path();
        std::fs::write(root.join("brief.md"), "Brief")?;
        // Sparse: it takes no space on disk, but reading it would take 64 GiB of memory.
        std::fs::File::create(root.join("video.mov"))?.set_len(64 << 30)?;
        std::fs::write(root.join("locked.md"), "Locked")?;
        std::fs::create_dir(root.join("private"))?;
        for locked in ["locked.md", "private"] {
            std::fs::set_permissions(root.join(locked), std::fs::Permissions::from_mode(0o000))?;
        }

        let import = read_folder(root);
        std::fs::set_permissions(root.join("private"), std::fs::Permissions::from_mode(0o700))?;
        let import = import?;

        assert_eq!(import.paths(), ["brief.md"]);
        assert_eq!(
            import.skipped,
            [
                ("locked.md".to_owned(), SkipReason::Unreadable),
                ("private".to_owned(), SkipReason::Unreadable),
                ("video.mov".to_owned(), SkipReason::TooLarge),
            ]
        );
        Ok(())
    }

    #[test]
    fn a_missing_folder_fails() {
        let missing = read_folder(Path::new("/definitely/not/here"));
        assert!(
            matches!(&missing, Err(error) if error.kind() == std::io::ErrorKind::NotFound
                && error.to_string() == "/definitely/not/here is not a folder"),
            "{missing:?}"
        );
    }

    #[test]
    fn a_folder_inside_a_project_is_relative_to_it() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        std::fs::create_dir_all(root.path().join("docs/specs"))?;
        assert_eq!(
            relative_inside(root.path(), &root.path().join("docs/specs")).as_deref(),
            Some("docs/specs")
        );
        let elsewhere = tempfile::tempdir()?;
        assert_eq!(relative_inside(root.path(), elsewhere.path()), None);
        Ok(())
    }
}
