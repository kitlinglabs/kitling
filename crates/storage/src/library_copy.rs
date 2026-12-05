//! A copy of a person's Library inside the verify sandbox.
//!
//! For `cargo xtask verify --library-copy` (docs/agent-verification.md): the database
//! snapshot, the rewrite that points every path the copy names at the sandbox, and the scan
//! that refuses a copy still naming a place outside it.
//!
//! The Library stores absolute paths into its person's home (Installation receipts, Targets'
//! install roots, Native sources, Projects, a symlink a link-only source left). A frame that
//! deleted a Resource from a copy still naming them would delete the person's real files, so
//! [`scan`] trusts no list of columns: it reads every text and blob value of every table and
//! every symlink, and any path under the real home but outside the sandbox, or any absolute
//! path outside the sandbox, is an [`Escape`].

use rusqlite::{Connection, OpenFlags, backup::Backup, types::ValueRef};
use std::collections::BTreeSet;
use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;
use thiserror::Error;

/// Why a copy could not be made, rewritten, or scanned.
#[derive(Debug, Error)]
pub enum LibraryCopyError {
    #[error("{path}: {source}")]
    Database {
        path: PathBuf,
        #[source]
        source: rusqlite::Error,
    },
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    /// A path the copy is fenced by or rewritten with is unusable.
    #[error("{0}")]
    Invalid(String),
}

/// A place in the copy that names somewhere outside the sandbox.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Escape {
    /// `table.column` for a database value, or the symlink's path.
    pub place: String,
    /// The path it names (cut to 200 characters).
    pub path: String,
}

impl fmt::Display for Escape {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} names {}", self.place, self.path)
    }
}

/// What a copy may name: places inside `sandbox` only. `home` is the sandbox's home (`~`);
/// `real_home` the person's, which nothing may name.
#[derive(Clone, Debug)]
pub struct Fence {
    real_home: String,
    sandbox: String,
    home: String,
}

impl Fence {
    /// # Errors
    ///
    /// Any path is relative or not valid UTF-8, `home` lies outside `sandbox`, or `sandbox`
    /// contains the real home's parent chain in a way that would let the real home pass
    /// (the sandbox is the real home or one of its ancestors).
    pub fn new(real_home: &Path, sandbox: &Path, home: &Path) -> Result<Self, LibraryCopyError> {
        let real_home = absolute_text(real_home)?;
        let sandbox = absolute_text(sandbox)?;
        let home = absolute_text(home)?;
        if !under(&home, &sandbox) {
            return Err(LibraryCopyError::Invalid(format!(
                "the sandbox home {home} is outside the sandbox {sandbox}"
            )));
        }
        if under(&real_home, &sandbox) {
            return Err(LibraryCopyError::Invalid(format!(
                "the sandbox {sandbox} holds the real home {real_home}"
            )));
        }
        Ok(Self {
            real_home,
            sandbox,
            home,
        })
    }

    /// Whether `path` (absolute, `~/…`, or relative to nothing) stays inside the sandbox once
    /// `.` and `..` are resolved.
    fn admits(&self, path: &str) -> bool {
        let absolute = if path == "~" {
            self.home.clone()
        } else if let Some(rest) = path.strip_prefix("~/") {
            format!("{}/{rest}", self.home)
        } else {
            path.to_owned()
        };
        normalized(&absolute).is_some_and(|path| under_ignoring_case(&path, &self.sandbox))
    }

    /// Every place `value` names outside the sandbox: any mention of the real home (in any
    /// letter case, JSON-escaped or not) that does not continue into the sandbox, and the
    /// value itself, each JSON string in it, or each segment of a length-prefixed key when it
    /// is an absolute or `~` path the sandbox does not hold.
    fn escapes(&self, value: &str) -> BTreeSet<String> {
        let unescaped = value.replace("\\/", "/");
        let mut found = BTreeSet::new();
        for start in occurrences_ignoring_case(&unescaped, &self.real_home) {
            let rest = &unescaped[start..];
            let end = rest
                .find(['"', '\'', '\n', '\r', '\t', '<', '>', '|'])
                .unwrap_or(rest.len());
            if !self.admits(&rest[..end]) {
                found.insert(rest[..end].to_owned());
            }
        }
        found.extend(
            path_candidates(value)
                .into_iter()
                .filter(|candidate| looks_like_path(candidate) && !self.admits(candidate)),
        );
        found
    }
}

/// Prefix rewrites, applied in one pass: each mention of a `from` path (at a path boundary)
/// becomes its `to`. The longest `from` wins where several match.
#[derive(Clone, Debug)]
pub struct Rewrite {
    prefixes: Vec<(String, String)>,
}

impl Rewrite {
    /// # Errors
    ///
    /// A path is relative or not UTF-8, or a `to` path holds a character JSON escapes (a quote,
    /// a backslash, or a control character), which a plain substitution inside JSON would break.
    pub fn new(
        pairs: impl IntoIterator<Item = (PathBuf, PathBuf)>,
    ) -> Result<Self, LibraryCopyError> {
        let mut prefixes = pairs
            .into_iter()
            .map(|(from, to)| {
                let to = absolute_text(&to)?;
                if to.contains(['"', '\\']) || to.chars().any(char::is_control) {
                    return Err(LibraryCopyError::Invalid(format!(
                        "{to} can't stand inside JSON unescaped"
                    )));
                }
                Ok((absolute_text(&from)?, to))
            })
            .collect::<Result<Vec<_>, _>>()?;
        prefixes.sort_by_key(|(from, _)| std::cmp::Reverse(from.len()));
        Ok(Self { prefixes })
    }

    /// `value` with every mention rewritten, or `None` when nothing changed. A value made of
    /// length-prefixed segments (`3:abc|5:/a/bc`, a usage target key) keeps its lengths right.
    #[must_use]
    pub fn text(&self, value: &str) -> Option<String> {
        if let Some(segments) = length_prefixed(value) {
            let rewritten: Vec<String> = segments
                .iter()
                .map(|segment| self.plain(segment).unwrap_or_else(|| (*segment).to_owned()))
                .collect();
            let encoded = rewritten
                .iter()
                .map(|segment| format!("{}:{segment}", segment.len()))
                .collect::<Vec<_>>()
                .join("|");
            return (encoded != value).then_some(encoded);
        }
        self.plain(value)
    }

    /// `path` rewritten, or `None` when no prefix applies.
    #[must_use]
    pub fn path(&self, path: &Path) -> Option<PathBuf> {
        let text = path.to_str()?;
        self.prefixes.iter().find_map(|(from, to)| {
            let rest = text.strip_prefix(from.as_str())?;
            (rest.is_empty() || rest.starts_with('/')).then(|| PathBuf::from(format!("{to}{rest}")))
        })
    }

    fn plain(&self, value: &str) -> Option<String> {
        let mut out = String::with_capacity(value.len());
        let mut changed = false;
        let mut index = 0;
        while index < value.len() {
            let rest = &value[index..];
            let matched = self.prefixes.iter().find(|(from, _)| {
                rest.starts_with(from.as_str()) && path_boundary(rest[from.len()..].chars().next())
            });
            if let Some((from, to)) = matched {
                out.push_str(to);
                index += from.len();
                changed = true;
            } else if let Some(character) = rest.chars().next() {
                out.push(character);
                index += character.len_utf8();
            }
        }
        changed.then_some(out)
    }
}

/// The paths a Library names that a copy needs in its sandbox home.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct NamedPaths {
    /// Files and folders to copy: Installation receipts' artifact roots and Native sources.
    pub copies: BTreeSet<PathBuf>,
    /// Folders to create empty: Targets' install roots, which a write may fill.
    pub folders: BTreeSet<PathBuf>,
}

/// Snapshots the database at `source` into a new file at `destination` with SQLite's online
/// backup, consistent while another process writes. `source` is opened read-only.
///
/// # Errors
///
/// Either database could not be opened, or the backup failed.
pub fn snapshot_database(source: &Path, destination: &Path) -> Result<(), LibraryCopyError> {
    let at = |path: &Path| {
        let path = path.to_path_buf();
        move |source| LibraryCopyError::Database { path, source }
    };
    let from = Connection::open_with_flags(
        source,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(at(source))?;
    let mut to = Connection::open(destination).map_err(at(destination))?;
    Backup::new(&from, &mut to)
        .and_then(|backup| backup.run_to_completion(256, Duration::from_millis(5), None))
        .map_err(at(destination))
}

/// The paths the Library at `database` names under `home`, read before any rewrite.
///
/// # Errors
///
/// The database could not be read.
pub fn named_paths(database: &Path, home: &Path) -> Result<NamedPaths, LibraryCopyError> {
    let connection = read_only(database)?;
    let strings = |sql: &str| strings(&connection, database, sql);
    let mut named = NamedPaths::default();
    let roots: BTreeSet<PathBuf> = strings("SELECT root_path FROM targets")?
        .into_iter()
        .map(PathBuf::from)
        .collect();
    let in_home = |path: &Path| path.starts_with(home) && path != home;
    for path in strings("SELECT artifact_root FROM installations")?
        .into_iter()
        .chain(strings("SELECT real_path FROM native_sources")?)
        .map(PathBuf::from)
    {
        // A Harness's whole folder (`~/.claude`) is never copied, only made.
        if roots.contains(&path) {
            named.folders.insert(path);
        } else if in_home(&path) {
            named.copies.insert(path);
        }
    }
    for json in strings("SELECT install_roots_json FROM targets")? {
        let roots: serde_json::Value = serde_json::from_str(&json).map_err(|source| {
            LibraryCopyError::Invalid(format!("install roots {json}: {source}"))
        })?;
        for root in roots
            .as_object()
            .into_iter()
            .flat_map(serde_json::Map::values)
        {
            if let Some(root) = root
                .as_str()
                .map(PathBuf::from)
                .filter(|root| in_home(root))
            {
                named.folders.insert(root);
            }
        }
    }
    named
        .folders
        .extend(roots.into_iter().filter(|root| in_home(root)));
    Ok(named)
}

/// The harnesses the Library at `database` has Targets for, by wire name.
///
/// # Errors
///
/// The database could not be read.
pub fn target_harnesses(database: &Path) -> Result<Vec<String>, LibraryCopyError> {
    strings(
        &read_only(database)?,
        database,
        "SELECT DISTINCT harness FROM targets ORDER BY harness",
    )
}

/// The first column of every row `sql` reads.
fn strings(
    connection: &Connection,
    database: &Path,
    sql: &str,
) -> Result<Vec<String>, LibraryCopyError> {
    let error = |source| LibraryCopyError::Database {
        path: database.to_path_buf(),
        source,
    };
    let mut statement = connection.prepare(sql).map_err(error)?;
    let rows = statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(error)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(error)
}

/// Rewrites every text value of every ordinary table in the database at `database`.
///
/// Triggers (the revision tables' immutability guards among them) are set aside for the
/// rewrite and put back, in one transaction. Returns how many values changed.
///
/// # Errors
///
/// The database could not be read or written.
pub fn rewrite_database(database: &Path, rewrite: &Rewrite) -> Result<usize, LibraryCopyError> {
    let mut connection =
        Connection::open(database).map_err(|source| LibraryCopyError::Database {
            path: database.to_path_buf(),
            source,
        })?;
    let error = |source| LibraryCopyError::Database {
        path: database.to_path_buf(),
        source,
    };
    let transaction = connection.transaction().map_err(error)?;
    let triggers = named_sql(&transaction, "trigger").map_err(error)?;
    for (name, _) in &triggers {
        transaction
            .execute_batch(&format!("DROP TRIGGER {}", quoted(name)))
            .map_err(error)?;
    }
    let mut changed = 0;
    for table in tables(&transaction).map_err(error)? {
        if table.is_virtual || table.shadow {
            continue;
        }
        for column in &table.columns {
            changed += rewrite_column(&transaction, &table, column, rewrite).map_err(error)?;
        }
    }
    for (_, sql) in &triggers {
        transaction.execute_batch(sql).map_err(error)?;
    }
    transaction.commit().map_err(error)?;
    Ok(changed)
}

/// Points every symlink under `root` whose absolute target `rewrite` maps at its new target.
/// Returns how many changed.
///
/// # Errors
///
/// A folder or link could not be read, or a link could not be replaced.
pub fn rewrite_symlinks(root: &Path, rewrite: &Rewrite) -> Result<usize, LibraryCopyError> {
    let mut changed = 0;
    for link in symlinks(root)? {
        let target = read_link(&link)?;
        if let Some(retargeted) = target
            .is_absolute()
            .then(|| rewrite.path(&target))
            .flatten()
        {
            let io = |source| LibraryCopyError::Io {
                path: link.clone(),
                source,
            };
            std::fs::remove_file(&link).map_err(io)?;
            std::os::unix::fs::symlink(&retargeted, &link).map_err(io)?;
            changed += 1;
        }
    }
    Ok(changed)
}

/// Every place the database at `database` (all tables, every text and blob value) and every
/// symlink under `folders` names outside `fence`. Empty when the copy is safe to open.
///
/// # Errors
///
/// The database or a folder could not be read. A caller treats an error as a refusal.
pub fn scan(
    database: &Path,
    folders: &[&Path],
    fence: &Fence,
) -> Result<Vec<Escape>, LibraryCopyError> {
    let connection = read_only(database)?;
    let error = |source| LibraryCopyError::Database {
        path: database.to_path_buf(),
        source,
    };
    let mut escapes = Vec::new();
    for table in tables(&connection).map_err(error)? {
        for column in &table.columns {
            let sql = format!("SELECT {} FROM {}", quoted(column), quoted(&table.name));
            let mut statement = connection.prepare(&sql).map_err(error)?;
            let mut rows = statement.query([]).map_err(error)?;
            while let Some(row) = rows.next().map_err(error)? {
                let text = match row.get_ref(0).map_err(error)? {
                    ValueRef::Text(bytes) | ValueRef::Blob(bytes) => String::from_utf8_lossy(bytes),
                    ValueRef::Null | ValueRef::Integer(_) | ValueRef::Real(_) => continue,
                };
                escapes.extend(fence.escapes(&text).into_iter().map(|path| Escape {
                    place: format!("{}.{column}", table.name),
                    path: path.chars().take(200).collect(),
                }));
            }
        }
    }
    for folder in folders {
        for link in symlinks(folder)? {
            let target = read_link(&link)?;
            let resolved = if target.is_absolute() {
                target.clone()
            } else {
                link.parent().unwrap_or(folder).join(&target)
            };
            if !resolved.to_str().is_some_and(|path| fence.admits(path)) {
                escapes.push(Escape {
                    place: link.display().to_string(),
                    path: target.display().to_string(),
                });
            }
        }
    }
    Ok(escapes)
}

struct Table {
    name: String,
    columns: Vec<String>,
    /// The columns naming a row: the primary key of a `WITHOUT ROWID` table, else `rowid`.
    key: Vec<String>,
    is_virtual: bool,
    /// An FTS table's own storage, written only through its virtual table.
    shadow: bool,
}

fn tables(connection: &Connection) -> rusqlite::Result<Vec<Table>> {
    let listed = named_sql(connection, "table")?;
    let virtual_names: Vec<&str> = listed
        .iter()
        .filter(|(_, sql)| {
            sql.trim_start()
                .to_ascii_uppercase()
                .starts_with("CREATE VIRTUAL")
        })
        .map(|(name, _)| name.as_str())
        .collect();
    let mut tables = Vec::new();
    for (name, sql) in &listed {
        if name.starts_with("sqlite_") {
            continue;
        }
        let mut statement = connection.prepare(&format!("PRAGMA table_info({})", quoted(name)))?;
        let info = statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(1)?, row.get::<_, i64>(5)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let without_rowid = sql.to_ascii_uppercase().contains("WITHOUT ROWID");
        let mut key: Vec<(i64, String)> = info
            .iter()
            .filter(|(_, pk)| *pk > 0)
            .map(|(column, pk)| (*pk, column.clone()))
            .collect();
        key.sort();
        tables.push(Table {
            name: name.clone(),
            columns: info.into_iter().map(|(column, _)| column).collect(),
            key: if without_rowid {
                key.into_iter().map(|(_, column)| column).collect()
            } else {
                vec!["rowid".to_owned()]
            },
            is_virtual: virtual_names.contains(&name.as_str()),
            shadow: virtual_names
                .iter()
                .any(|virtual_name| name.starts_with(&format!("{virtual_name}_"))),
        });
    }
    Ok(tables)
}

fn rewrite_column(
    connection: &Connection,
    table: &Table,
    column: &str,
    rewrite: &Rewrite,
) -> rusqlite::Result<usize> {
    let keys = table.key.iter().map(|key| quoted(key)).collect::<Vec<_>>();
    let mut changes: Vec<(Vec<rusqlite::types::Value>, String)> = Vec::new();
    {
        let sql = format!(
            "SELECT {}, {} FROM {} WHERE typeof({1}) = 'text'",
            keys.join(", "),
            quoted(column),
            quoted(&table.name)
        );
        let mut statement = connection.prepare(&sql)?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let value: String = row.get(keys.len())?;
            if let Some(rewritten) = rewrite.text(&value) {
                let key = (0..keys.len())
                    .map(|index| row.get::<_, rusqlite::types::Value>(index))
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                changes.push((key, rewritten));
            }
        }
    }
    let condition = keys
        .iter()
        .enumerate()
        .map(|(index, key)| format!("{key} = ?{}", index + 2))
        .collect::<Vec<_>>()
        .join(" AND ");
    let mut update = connection.prepare(&format!(
        "UPDATE {} SET {} = ?1 WHERE {condition}",
        quoted(&table.name),
        quoted(column)
    ))?;
    for (key, value) in &changes {
        let mut parameters: Vec<&dyn rusqlite::ToSql> = vec![value];
        parameters.extend(key.iter().map(|value| value as &dyn rusqlite::ToSql));
        update.execute(parameters.as_slice())?;
    }
    Ok(changes.len())
}

fn named_sql(connection: &Connection, kind: &str) -> rusqlite::Result<Vec<(String, String)>> {
    let mut statement = connection.prepare(
        "SELECT name, sql FROM sqlite_master WHERE type = ?1 AND sql IS NOT NULL ORDER BY name",
    )?;
    statement
        .query_map([kind], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect()
}

fn read_only(database: &Path) -> Result<Connection, LibraryCopyError> {
    Connection::open_with_flags(
        database,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|source| LibraryCopyError::Database {
        path: database.to_path_buf(),
        source,
    })
}

fn quoted(identifier: &str) -> String {
    format!("\"{}\"", identifier.replace('"', "\"\""))
}

/// Every symlink under `root` (not followed), `root` included when it is one.
fn symlinks(root: &Path) -> Result<Vec<PathBuf>, LibraryCopyError> {
    let io = |path: &Path| {
        let path = path.to_path_buf();
        move |source| LibraryCopyError::Io { path, source }
    };
    let mut found = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(path) = pending.pop() {
        let kind = match std::fs::symlink_metadata(&path) {
            Ok(metadata) => metadata.file_type(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && path == root => continue,
            Err(error) => return Err(io(&path)(error)),
        };
        if kind.is_symlink() {
            found.push(path);
        } else if kind.is_dir() {
            for entry in std::fs::read_dir(&path).map_err(io(&path))? {
                pending.push(entry.map_err(io(&path))?.path());
            }
        }
    }
    Ok(found)
}

fn read_link(link: &Path) -> Result<PathBuf, LibraryCopyError> {
    std::fs::read_link(link).map_err(|source| LibraryCopyError::Io {
        path: link.to_path_buf(),
        source,
    })
}

fn absolute_text(path: &Path) -> Result<String, LibraryCopyError> {
    let text = path
        .to_str()
        .filter(|_| path.is_absolute())
        .ok_or_else(|| {
            LibraryCopyError::Invalid(format!("{} is not an absolute UTF-8 path", path.display()))
        })?;
    normalized(text).ok_or_else(|| LibraryCopyError::Invalid(format!("{text} climbs above /")))
}

/// `path` with `.`, `..`, repeated and trailing separators resolved lexically; `None` when it
/// climbs above `/` or is not absolute.
fn normalized(path: &str) -> Option<String> {
    let path = Path::new(path);
    if !path.is_absolute() {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    for component in path.components() {
        match component {
            Component::RootDir | Component::CurDir => {}
            Component::ParentDir => {
                parts.pop()?;
            }
            Component::Normal(part) => parts.push(part.to_str()?),
            Component::Prefix(_) => return None,
        }
    }
    Some(format!("/{}", parts.join("/")))
}

fn under(path: &str, root: &str) -> bool {
    path == root
        || path
            .strip_prefix(root)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// [`under`] ignoring ASCII case: the Mac's file system does, so `/users/ADA` is `/Users/ada`.
fn under_ignoring_case(path: &str, root: &str) -> bool {
    under(&path.to_ascii_lowercase(), &root.to_ascii_lowercase())
}

/// Where `needle` starts in `haystack`, ignoring ASCII case, at a path boundary after it.
fn occurrences_ignoring_case(haystack: &str, needle: &str) -> Vec<usize> {
    let lower = haystack.to_ascii_lowercase();
    let needle = needle.to_ascii_lowercase();
    lower
        .match_indices(&needle)
        .map(|(start, _)| start)
        .filter(|start| path_boundary(lower[start + needle.len()..].chars().next()))
        .collect()
}

/// Whether `next` can follow a path's last name: the end, a separator, or punctuation that no
/// file name in the copy's paths continues with.
fn path_boundary(next: Option<char>) -> bool {
    next.is_none_or(|character| {
        !(character.is_alphanumeric() || matches!(character, '-' | '_' | '.'))
    })
}

/// Whether `value` is a path a Library acts on: `~` or `~/…`, or `/` followed by a plain
/// first name, on one line. Prose and code that start with `/` (`/**`, `//`) are not.
fn looks_like_path(value: &str) -> bool {
    if value.contains(['\n', '\r']) {
        return false;
    }
    if value == "~" || value.starts_with("~/") {
        return true;
    }
    value.strip_prefix('/').is_some_and(|rest| {
        let first = rest.split('/').next().unwrap_or_default();
        first
            .chars()
            .next()
            .is_some_and(|character| character.is_alphanumeric() || matches!(character, '.' | '_'))
            && first.chars().all(|character| {
                character.is_alphanumeric() || matches!(character, '.' | '_' | '-' | ' ')
            })
    })
}

/// `value`, each JSON string inside it, and each segment of a length-prefixed key.
fn path_candidates(value: &str) -> Vec<String> {
    let mut candidates = vec![value.to_owned()];
    if value.starts_with(['{', '['])
        && let Ok(json) = serde_json::from_str::<serde_json::Value>(value)
    {
        json_strings(&json, &mut candidates);
    }
    if let Some(segments) = length_prefixed(value) {
        candidates.extend(segments.into_iter().map(str::to_owned));
    }
    candidates
}

fn json_strings(value: &serde_json::Value, into: &mut Vec<String>) {
    match value {
        serde_json::Value::String(text) => into.push(text.clone()),
        serde_json::Value::Array(items) => items.iter().for_each(|item| json_strings(item, into)),
        serde_json::Value::Object(map) => {
            for (key, item) in map {
                into.push(key.clone());
                json_strings(item, into);
            }
        }
        serde_json::Value::Null | serde_json::Value::Bool(_) | serde_json::Value::Number(_) => {}
    }
}

/// The segments of `value` when the whole of it is two or more `<byte length>:<text>`
/// segments joined by `|` (a usage target key), else `None`.
fn length_prefixed(value: &str) -> Option<Vec<&str>> {
    let mut segments = Vec::new();
    let mut rest = value;
    loop {
        let colon = rest.find(':')?;
        let length: usize = rest[..colon].parse().ok()?;
        let body = rest.get(colon + 1..colon + 1 + length)?;
        segments.push(body);
        rest = &rest[colon + 1 + length..];
        if rest.is_empty() {
            break;
        }
        rest = rest.strip_prefix('|')?;
    }
    (segments.len() >= 2).then_some(segments)
}

#[cfg(test)]
#[path = "library_copy_tests.rs"]
mod tests;
