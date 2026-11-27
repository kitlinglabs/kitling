//! Reading a folder into a Context: each text file becomes a note, or a file reference when the
//! folder belongs to a Project.

use std::path::Path;

use domain::content_proposal::NoteChange;
use domain::identifiers::CanonicalRelativePath;
use domain::prompt_context::ContextDocument;
use domain::tokens::approximate_tokens;

/// Above this many tokens, an import asks before it saves.
pub const LARGE_IMPORT_TOKENS: u64 = 200_000;

/// Why a file in the folder was left out.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SkipReason {
    /// Hidden, or ignored by the folder's `.gitignore`.
    Ignored,
    /// Not UTF-8 text.
    NotText,
    /// Larger than one note may be.
    TooLarge,
    /// A name that cannot be a note path.
    BadName,
}

impl SkipReason {
    /// Plain words for the reason, for a summary of what was left out.
    #[must_use]
    pub const fn describe(self) -> &'static str {
        match self {
            Self::Ignored => "hidden or ignored",
            Self::NotText => "not text",
            Self::TooLarge => "too large",
            Self::BadName => "unusable name",
        }
    }
}

/// What reading a folder found: the text files, in path order, and the files left out.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct FolderImport {
    /// Each text file as a note at its path inside the folder.
    pub notes: Vec<NoteChange>,
    /// Paths of skipped files with why. Ignored files are counted, not listed.
    pub skipped: Vec<(String, SkipReason)>,
    /// How many hidden or ignored entries were left out.
    pub ignored_count: usize,
    /// Approximate tokens of every note.
    pub token_count: u64,
}

impl FolderImport {
    /// The note paths, for referencing the same files instead of copying them.
    #[must_use]
    pub fn paths(&self) -> Vec<String> {
        self.notes.iter().map(|note| note.path.clone()).collect()
    }
}

/// Reads every text file under `folder`, skipping hidden files, files the folder's `.gitignore`
/// ignores, binary files, and files too large for a note.
///
/// # Errors
///
/// Returns the walk's error when `folder` cannot be read.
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
    // Count what the walk leaves out by walking again without filters.
    let everything = ignore::WalkBuilder::new(folder)
        .standard_filters(false)
        .build()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_some_and(|kind| kind.is_file()))
        .count();
    let mut seen = 0;
    for entry in walk {
        let entry = entry.map_err(|error| std::io::Error::other(error.to_string()))?;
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
        let bytes = std::fs::read(entry.path())?;
        if bytes.len() > ContextDocument::MAX_BODY_BYTES {
            import.skipped.push((path, SkipReason::TooLarge));
            continue;
        }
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

/// `folder` relative to `root` as a canonical path, when `folder` is inside `root`.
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

    #[test]
    fn a_missing_folder_fails() {
        assert!(read_folder(Path::new("/definitely/not/here")).is_err());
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
