//! Reading a fetched tree: `ls-tree -r -t -l -z` streamed through the shared bundle entry
//! checks and stopped at the first broken limit, then blobs read with `cat-file --batch`. No
//! filter, `textconv`, checkout, or hook ever runs.

use std::io::{BufRead, Write};

use domain::trust::remote_text;
use domain::upstream::{UpstreamFile, UpstreamPath};
use harnesses::bundle_entries::{
    BundleLimits, BundleRefusal, EntryChecks, EntryDecision, EntryKind, EntryOptions, SkipReason,
    SkippedEntry,
};

use super::{GitError, Limit};

/// One blob to read: its bundle-relative path, object id, size, and mode.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct TreeFile {
    pub(super) path: String,
    pub(super) object: String,
    pub(super) size: u64,
    pub(super) executable: bool,
}

/// The files of a tree under the source path, and what was left out.
#[derive(Debug, Default)]
pub(super) struct Tree {
    pub(super) files: Vec<TreeFile>,
    pub(super) skipped: Vec<SkippedEntry>,
}

/// Reads `ls-tree -r -t -l -z` output of the tree at `prefix` (the whole tree for `None`).
///
/// Every entry passes [`EntryChecks`] before the next is read; the read stops at the first
/// refusal, at `max_entries` entries of any kind, or when a file is larger than the bundle's
/// file limit. Symlinks (120000) and gitlinks (160000) are skipped and reported, as are
/// version-control folders and everything inside them.
pub(super) fn read_tree(
    stream: impl BufRead,
    prefix: Option<&str>,
    limits: BundleLimits,
    max_entries: usize,
) -> Result<Tree, GitError> {
    let mut checks = EntryChecks::new(
        limits,
        EntryOptions {
            skip_version_control: true,
        },
    );
    let mut files = Vec::new();
    let mut skipped_folders: Vec<String> = Vec::new();
    let mut entries = 0_usize;
    let mut found_prefix = prefix.is_none();
    for record in stream.split(0) {
        let record = record.map_err(|error| GitError::Failed {
            excerpt: remote_text(&error.to_string()),
        })?;
        entries += 1;
        if entries > max_entries {
            return Err(GitError::LimitExceeded(Limit::TreeEntries(max_entries)));
        }
        let entry = parse_record(&record)?;
        // Strip the source path; its ancestors and itself are listed too and are not part of
        // the bundle.
        let relative = match prefix {
            None => entry.path,
            Some(prefix) => {
                let Some(rest) = entry
                    .path
                    .strip_prefix(prefix.as_bytes())
                    .and_then(|rest| rest.strip_prefix(b"/"))
                else {
                    continue;
                };
                found_prefix = true;
                rest
            }
        };
        let (parent, name) = relative
            .iter()
            .rposition(|byte| *byte == b'/')
            .map_or((&[][..], relative), |index| {
                (&relative[..index], &relative[index + 1..])
            });
        let parent =
            std::str::from_utf8(parent).map_err(|_| refusal(&BundleRefusal::NonUtf8Name))?;
        if skipped_folders.iter().any(|folder| {
            parent
                .strip_prefix(folder.as_str())
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        }) {
            continue;
        }
        let path = EntryChecks::join(parent, name).map_err(|refused| refusal(&refused))?;
        // The snapshot checks paths again, but only after every blob is read; refusing a control
        // character or `:`-leading name here stops before any blob is read.
        if UpstreamPath::parse(&path).is_err() {
            return Err(GitError::BundleRefused(format!(
                "the source holds an unsafe path: {}",
                remote_text(&path)
            )));
        }
        let kind = entry_kind(entry.mode, entry.size);
        match checks.admit(&path, kind).map_err(|refused| match refused {
            BundleRefusal::TooManyFiles(files) => GitError::LimitExceeded(Limit::Files(files)),
            BundleRefusal::TooLarge(bytes) => GitError::LimitExceeded(Limit::TotalBytes(bytes)),
            other => refusal(&other),
        })? {
            EntryDecision::Read => files.push(TreeFile {
                path,
                object: entry.object,
                size: entry.size,
                executable: matches!(
                    kind,
                    EntryKind::File {
                        executable: true,
                        ..
                    }
                ),
            }),
            EntryDecision::Descend => {}
            EntryDecision::Skip => {
                let reason = checks.skipped().last().map(|skipped| skipped.reason);
                if reason == Some(SkipReason::Oversized) {
                    return Err(GitError::LimitExceeded(Limit::FileBytes(limits.file_bytes)));
                }
                if kind == EntryKind::Directory {
                    skipped_folders.push(path);
                }
            }
        }
    }
    if !found_prefix {
        return Err(GitError::PathNotFound {
            path: prefix.unwrap_or_default().to_owned(),
        });
    }
    Ok(Tree {
        files,
        skipped: checks.skipped().to_vec(),
    })
}

/// What a tree mode is. Gitlinks (160000) and any mode git does not write for a regular file
/// are special entries, skipped and reported.
const fn entry_kind(mode: &[u8], size: u64) -> EntryKind {
    match mode {
        b"100644" => EntryKind::File {
            executable: false,
            size,
        },
        b"100755" => EntryKind::File {
            executable: true,
            size,
        },
        b"040000" => EntryKind::Directory,
        b"120000" => EntryKind::Symlink,
        _ => EntryKind::Special,
    }
}

/// One `ls-tree -l -z` record: `<mode> SP <type> SP <object> SP+ <size> TAB <path>`.
struct Record<'a> {
    mode: &'a [u8],
    object: String,
    size: u64,
    path: &'a [u8],
}

fn parse_record(record: &[u8]) -> Result<Record<'_>, GitError> {
    let malformed = || GitError::Failed {
        excerpt: "git listed a tree entry Kitling could not read".to_owned(),
    };
    let tab = record
        .iter()
        .position(|byte| *byte == b'\t')
        .ok_or_else(malformed)?;
    let (head, path) = (&record[..tab], &record[tab + 1..]);
    let mut fields = head
        .split(|byte| *byte == b' ')
        .filter(|field| !field.is_empty());
    let mode = fields.next().ok_or_else(malformed)?;
    let _kind = fields.next().ok_or_else(malformed)?;
    let object = fields
        .next()
        .filter(|object| object.iter().all(u8::is_ascii_hexdigit))
        .and_then(|object| std::str::from_utf8(object).ok())
        .ok_or_else(malformed)?
        .to_owned();
    // Trees and gitlinks have no size (`-`).
    let size = fields
        .next()
        .and_then(|size| std::str::from_utf8(size).ok())
        .map_or(0, |size| size.parse().unwrap_or(0));
    Ok(Record {
        mode,
        object,
        size,
        path,
    })
}

fn refusal(refused: &BundleRefusal) -> GitError {
    GitError::BundleRefused(remote_text(&refused.to_string()))
}

/// Reads every file's blob through one `cat-file --batch` process: `stdin` takes object ids,
/// `stdout` answers `<object> blob <size>` and the bytes. A missing object, another type, or a
/// size other than the tree listed is refused.
pub(super) fn read_blobs(
    files: &[TreeFile],
    stdin: &mut impl Write,
    stdout: &mut impl BufRead,
) -> Result<Vec<UpstreamFile>, GitError> {
    let corrupt = |what: &str| GitError::Cache(format!("the cached repository is damaged: {what}"));
    let mut read = Vec::with_capacity(files.len());
    for file in files {
        writeln!(stdin, "{}", file.object)
            .and_then(|()| stdin.flush())
            .map_err(|_| corrupt("cat-file stopped"))?;
        let mut header = String::new();
        stdout
            .read_line(&mut header)
            .map_err(|_| corrupt("cat-file stopped"))?;
        let mut fields = header.split_whitespace();
        let (object, kind, size) = (fields.next(), fields.next(), fields.next());
        if object != Some(file.object.as_str()) || kind != Some("blob") {
            return Err(corrupt("an object is missing or has another type"));
        }
        if size.and_then(|size| size.parse::<u64>().ok()) != Some(file.size) {
            return Err(corrupt("an object's size changed"));
        }
        let length = usize::try_from(file.size).map_err(|_| corrupt("an object is too large"))?;
        let mut content = vec![0_u8; length];
        stdout
            .read_exact(&mut content)
            .map_err(|_| corrupt("an object was cut short"))?;
        let mut newline = [0_u8; 1];
        stdout
            .read_exact(&mut newline)
            .map_err(|_| corrupt("an object was cut short"))?;
        read.push(UpstreamFile {
            path: file.path.clone(),
            content,
            executable: file.executable,
        });
    }
    Ok(read)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufReader, Read};

    /// An endless `ls-tree` stream: the reader must stop on its own.
    struct Endless {
        index: u64,
        pending: Vec<u8>,
        served: std::rc::Rc<std::cell::Cell<u64>>,
    }

    impl Read for Endless {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            if self.pending.is_empty() {
                self.index += 1;
                self.served.set(self.index);
                self.pending = format!(
                    "100644 blob {} {:>7}\tlink-{}\0",
                    "a".repeat(40),
                    1,
                    self.index
                )
                .into_bytes();
                if self.index.is_multiple_of(2) {
                    // Symlinks count against the entry limit even though they hold no bytes.
                    self.pending = format!(
                        "120000 blob {} {:>7}\tl-{}\0",
                        "b".repeat(40),
                        1,
                        self.index
                    )
                    .into_bytes();
                }
            }
            let length = buffer.len().min(self.pending.len());
            buffer[..length].copy_from_slice(&self.pending[..length]);
            self.pending.drain(..length);
            Ok(length)
        }
    }

    /// A tree over the entry limit stops after the limit, never reading the rest.
    #[test]
    fn an_endless_tree_stops_at_the_entry_limit() {
        let served = std::rc::Rc::new(std::cell::Cell::new(0));
        let stream = BufReader::new(Endless {
            index: 0,
            pending: Vec::new(),
            served: std::rc::Rc::clone(&served),
        });
        let limits = BundleLimits {
            files: 1_000_000,
            ..BundleLimits::STANDARD
        };
        let result = read_tree(stream, None, limits, 50);
        assert!(matches!(
            result,
            Err(GitError::LimitExceeded(Limit::TreeEntries(50)))
        ));
        assert!(served.get() <= 52, "read {} entries", served.get());
    }

    #[test]
    fn records_map_modes_and_strip_the_source_path() -> Result<(), GitError> {
        let listing = [
            "040000 tree 1111111111111111111111111111111111111111       -\tskills",
            "040000 tree 2222222222222222222222222222222222222222       -\tskills/x",
            "100644 blob 3333333333333333333333333333333333333333      12\tskills/x/SKILL.md",
            "100755 blob 4444444444444444444444444444444444444444       3\tskills/x/run.sh",
            "120000 blob 5555555555555555555555555555555555555555       4\tskills/x/link",
            "160000 commit 6666666666666666666666666666666666666666       -\tskills/x/sub",
            "040000 tree 7777777777777777777777777777777777777777       -\tskills/x/.git",
            "100644 blob 8888888888888888888888888888888888888888       1\tskills/x/.git/config",
            "100644 blob 9999999999999999999999999999999999999999       1\tskills/xy/other",
        ]
        .join("\0");
        let tree = read_tree(
            listing.as_bytes(),
            Some("skills/x"),
            BundleLimits::STANDARD,
            100,
        )?;
        let paths = tree
            .files
            .iter()
            .map(|file| (file.path.as_str(), file.executable, file.size))
            .collect::<Vec<_>>();
        assert_eq!(paths, vec![("SKILL.md", false, 12), ("run.sh", true, 3)]);
        let skipped = tree
            .skipped
            .iter()
            .map(|entry| (entry.path.as_str(), entry.reason))
            .collect::<Vec<_>>();
        assert_eq!(
            skipped,
            vec![
                ("link", SkipReason::Symlink),
                ("sub", SkipReason::Special),
                (".git", SkipReason::VersionControl)
            ]
        );
        Ok(())
    }
}
