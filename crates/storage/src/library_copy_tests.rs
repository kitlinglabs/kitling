use super::*;
use crate::library_store::LibraryStore;
use rusqlite::params;

/// A small Library naming a person's home at `/Users/ada`: a Skill whose Native source and
/// Installation receipt sit in `~/.claude/skills`, its Target, a usage key, the recorded
/// harness home, and a verified file inside the Library's own folder.
struct Synthetic {
    _root: tempfile::TempDir,
    library: PathBuf,
    database: PathBuf,
    sandbox: PathBuf,
}

const REAL_HOME: &str = "/Users/ada";
const REAL_LIBRARY: &str = "/Users/ada/Library/Application Support/Kitling/Library";

fn synthetic() -> Synthetic {
    let root = tempfile::tempdir().unwrap_or_else(|error| panic!("temporary folder: {error}"));
    let sandbox = root
        .path()
        .canonicalize()
        .unwrap_or_else(|error| panic!("canonical temporary folder: {error}"))
        .join("sandbox");
    let library = sandbox.join("data");
    std::fs::create_dir_all(sandbox.join("home"))
        .and_then(|()| std::fs::create_dir_all(&library))
        .unwrap_or_else(|error| panic!("sandbox folders: {error}"));
    drop(LibraryStore::open(&library).unwrap_or_else(|error| panic!("new Library: {error}")));
    let database = library.join("workspace.db");
    let connection = Connection::open(&database).unwrap_or_else(|error| panic!("open: {error}"));
    let skill = format!("{REAL_HOME}/.claude/skills/review");
    let payload = serde_json::json!({
        "id": "r1",
        "sources": [{
            "id": "s1", "harness": "claude-code", "scope": "user",
            "status": "in-sync", "realPath": skill,
        }],
    })
    .to_string();
    let install_roots = serde_json::json!({
        "skill": format!("{REAL_HOME}/.claude/skills"),
        "instruction": format!("{REAL_HOME}/.claude"),
    })
    .to_string();
    let extra = serde_json::json!({
        "absolutePath": format!("{skill}/SKILL.md"),
        "files": [{"relativePath": "SKILL.md", "absolutePath": format!("{skill}/SKILL.md")}],
    })
    .to_string();
    let root_path = format!("{REAL_HOME}/.claude");
    let identity = [
        "claude-code:user:user",
        "claude-code",
        "user",
        "Claude Code",
        &root_path,
    ]
    .iter()
    .map(|part| format!("{}:{part}", part.len()))
    .collect::<Vec<_>>()
    .join("|");
    let statements: [(&str, Vec<String>); 6] = [
        (
            "INSERT INTO resources (id, name, description, kind, tags_json, file_count, \
             source_count, payload_json) VALUES ('r1', 'Review', '', 'skill', '[]', 1, 1, ?1)",
            vec![payload],
        ),
        (
            "INSERT INTO targets (id, harness, scope, label, root_path, available, \
             install_roots_json) VALUES ('claude-code:user:user', 'claude-code', 'user', \
             'Claude Code', ?1, 1, ?2)",
            vec![root_path, install_roots],
        ),
        (
            "INSERT INTO installations (id, resource_id, target_id, harness, scope, \
             target_label, status, artifact_root, extra_json) VALUES ('i1', 'r1', \
             'claude-code:user:user', 'claude-code', 'user', 'Claude Code', 'in-sync', ?1, ?2)",
            vec![skill, extra],
        ),
        (
            "INSERT INTO resource_token_footprints (resource_id, bundle_digest, harness, scope, \
             target_identity, primary_relative_path, tokenizer_profile, \
             adapter_contract_version, instruction_tokens, supporting_text_tokens, \
             full_text_tokens, excluded_file_count, computed_at_ms) VALUES ('r1', 'd', \
             'claude-code', 'user', ?1, 'SKILL.md', 'p', 1, 1, 1, 1, 0, 0)",
            vec![identity],
        ),
        (
            "INSERT OR REPLACE INTO workspace_meta (key, value) VALUES ('harness_home', ?1)",
            vec![REAL_HOME.to_owned()],
        ),
        (
            "INSERT INTO file_verifications (path, size, mtime_ns, inode, digest, \
             verified_at_ms) VALUES (?1, 1, 1, 1, 'd', 0)",
            vec![format!("{REAL_LIBRARY}/resources/r1/canonical/SKILL.md")],
        ),
    ];
    for (sql, values) in statements {
        connection
            .execute(sql, rusqlite::params_from_iter(values))
            .unwrap_or_else(|error| panic!("{sql}: {error}"));
    }
    Synthetic {
        _root: root,
        library,
        database,
        sandbox,
    }
}

impl Synthetic {
    fn home(&self) -> PathBuf {
        self.sandbox.join("home")
    }

    fn rewrite(&self) -> Rewrite {
        Rewrite::new([
            (PathBuf::from(REAL_LIBRARY), self.library.clone()),
            (PathBuf::from(REAL_HOME), self.home()),
        ])
        .unwrap_or_else(|error| panic!("rewrite: {error}"))
    }

    fn fence(&self) -> Fence {
        Fence::new(Path::new(REAL_HOME), &self.sandbox, &self.home())
            .unwrap_or_else(|error| panic!("fence: {error}"))
    }

    fn value(&self, sql: &str) -> String {
        Connection::open(&self.database)
            .and_then(|connection| connection.query_row(sql, [], |row| row.get(0)))
            .unwrap_or_else(|error| panic!("{sql}: {error}"))
    }

    fn scan(&self) -> Vec<Escape> {
        scan(
            &self.database,
            &[&self.home(), &self.library],
            &self.fence(),
        )
        .unwrap_or_else(|error| panic!("scan: {error}"))
    }
}

#[test]
fn the_rewrite_points_receipts_targets_and_native_sources_at_the_sandbox() {
    let library = synthetic();
    let home = library.home().display().to_string();
    let changed = rewrite_database(&library.database, &library.rewrite())
        .unwrap_or_else(|error| panic!("rewrite: {error}"));

    assert_eq!(changed, 9);
    assert_eq!(
        library.value("SELECT artifact_root FROM installations"),
        format!("{home}/.claude/skills/review")
    );
    assert_eq!(
        library
            .value("SELECT json_extract(extra_json, '$.files[0].absolutePath') FROM installations"),
        format!("{home}/.claude/skills/review/SKILL.md")
    );
    assert_eq!(
        library.value("SELECT root_path FROM targets"),
        format!("{home}/.claude")
    );
    assert_eq!(
        library.value("SELECT json_extract(install_roots_json, '$.skill') FROM targets"),
        format!("{home}/.claude/skills")
    );
    assert_eq!(
        library.value("SELECT real_path FROM native_sources"),
        format!("{home}/.claude/skills/review")
    );
    assert_eq!(
        library.value("SELECT value FROM workspace_meta WHERE key = 'harness_home'"),
        home
    );
    assert_eq!(
        library.value("SELECT path FROM file_verifications"),
        format!(
            "{}/resources/r1/canonical/SKILL.md",
            library.library.display()
        )
    );
    let root = format!("{home}/.claude");
    assert_eq!(
        library.value("SELECT target_identity FROM resource_token_footprints"),
        format!(
            "21:claude-code:user:user|11:claude-code|4:user|11:Claude Code|{}:{root}",
            root.len()
        )
    );
    assert_eq!(library.scan(), Vec::new());
}

#[test]
fn the_rewrite_keeps_every_trigger() {
    let library = synthetic();
    let count = |library: &Synthetic| {
        Connection::open(&library.database)
            .and_then(|connection| {
                connection.query_row(
                    "SELECT count(*) FROM sqlite_master WHERE type = 'trigger'",
                    [],
                    |row| row.get::<_, i64>(0),
                )
            })
            .unwrap_or_else(|error| panic!("count: {error}"))
    };
    let before = count(&library);

    rewrite_database(&library.database, &library.rewrite())
        .unwrap_or_else(|error| panic!("rewrite: {error}"));

    assert!(before > 0);
    assert_eq!(count(&library), before);
}

#[test]
fn the_scan_refuses_a_copy_with_one_unrewritten_path() {
    let library = synthetic();
    rewrite_database(&library.database, &library.rewrite())
        .unwrap_or_else(|error| panic!("rewrite: {error}"));
    Connection::open(&library.database)
        .and_then(|connection| {
            connection.execute(
                "UPDATE installations SET artifact_root = ?1",
                params![format!("{REAL_HOME}/.claude/skills/review")],
            )
        })
        .unwrap_or_else(|error| panic!("unrewrite: {error}"));

    assert_eq!(
        library.scan(),
        vec![Escape {
            place: "installations.artifact_root".to_owned(),
            path: format!("{REAL_HOME}/.claude/skills/review"),
        }]
    );
}

#[test]
fn the_scan_refuses_the_real_home_in_another_letter_case_or_escaped() {
    let library = synthetic();
    rewrite_database(&library.database, &library.rewrite())
        .unwrap_or_else(|error| panic!("rewrite: {error}"));
    Connection::open(&library.database)
        .and_then(|connection| {
            connection.execute(
                "UPDATE workspace_meta SET value = ?1 WHERE key = 'harness_home'",
                params![r#"{"home":"\/users\/ADA\/.claude"}"#],
            )
        })
        .unwrap_or_else(|error| panic!("unrewrite: {error}"));

    let places: Vec<String> = library
        .scan()
        .into_iter()
        .map(|escape| escape.place)
        .collect();
    assert_eq!(places, vec!["workspace_meta.value".to_owned()]);
}

#[test]
fn the_scan_refuses_an_absolute_path_outside_the_sandbox_and_a_climb_out_of_it() {
    let library = synthetic();
    rewrite_database(&library.database, &library.rewrite())
        .unwrap_or_else(|error| panic!("rewrite: {error}"));
    let climb = format!("{}/home/../../../outside", library.sandbox.display());
    Connection::open(&library.database)
        .and_then(|connection| {
            connection.execute(
                "UPDATE targets SET install_roots_json = json_object('skill', '/opt/skills', \
                 'agent', ?1)",
                params![climb],
            )
        })
        .unwrap_or_else(|error| panic!("unrewrite: {error}"));

    let paths: BTreeSet<String> = library
        .scan()
        .into_iter()
        .map(|escape| escape.path)
        .collect();
    assert_eq!(paths, BTreeSet::from(["/opt/skills".to_owned(), climb]));
}

#[test]
fn symlinks_into_the_real_home_are_pointed_at_the_sandbox_and_others_refused() {
    let library = synthetic();
    rewrite_database(&library.database, &library.rewrite())
        .unwrap_or_else(|error| panic!("rewrite: {error}"));
    let skills = library.home().join(".agents/skills");
    std::fs::create_dir_all(&skills).unwrap_or_else(|error| panic!("skills: {error}"));
    let plugin = format!("{REAL_HOME}/.claude/plugins/cache/tools/skills/lint");
    std::os::unix::fs::symlink(&plugin, skills.join("lint"))
        .unwrap_or_else(|error| panic!("link: {error}"));
    std::os::unix::fs::symlink("../../../../escape", skills.join("climb"))
        .unwrap_or_else(|error| panic!("link: {error}"));

    let changed = rewrite_symlinks(&library.home(), &library.rewrite())
        .unwrap_or_else(|error| panic!("rewrite links: {error}"));

    assert_eq!(changed, 1);
    assert_eq!(
        std::fs::read_link(skills.join("lint")).unwrap_or_else(|error| panic!("{error}")),
        library
            .home()
            .join(".claude/plugins/cache/tools/skills/lint")
    );
    assert_eq!(
        library.scan(),
        vec![Escape {
            place: skills.join("climb").display().to_string(),
            path: "../../../../escape".to_owned(),
        }]
    );
}

#[test]
fn named_paths_are_the_receipts_native_sources_and_install_roots_never_a_harness_home() {
    let library = synthetic();

    let named = named_paths(&library.database, Path::new(REAL_HOME))
        .unwrap_or_else(|error| panic!("named: {error}"));

    assert_eq!(
        named,
        NamedPaths {
            copies: BTreeSet::from([PathBuf::from(format!("{REAL_HOME}/.claude/skills/review"))]),
            folders: BTreeSet::from([
                PathBuf::from(format!("{REAL_HOME}/.claude")),
                PathBuf::from(format!("{REAL_HOME}/.claude/skills")),
            ]),
        }
    );
}

#[test]
fn the_snapshot_copies_a_database_without_writing_to_it() {
    let library = synthetic();
    let copy = library.sandbox.join("snapshot.db");
    let modified = || {
        std::fs::metadata(&library.database)
            .and_then(|metadata| metadata.modified())
            .unwrap_or_else(|error| panic!("{error}"))
    };
    let before = modified();

    snapshot_database(&library.database, &copy).unwrap_or_else(|error| panic!("{error}"));

    assert_eq!(modified(), before);
    let installed: String = Connection::open(&copy)
        .and_then(|connection| {
            connection.query_row("SELECT artifact_root FROM installations", [], |row| {
                row.get(0)
            })
        })
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(installed, format!("{REAL_HOME}/.claude/skills/review"));
}

#[test]
fn a_fence_refuses_a_sandbox_holding_the_real_home() {
    assert!(
        Fence::new(
            Path::new("/Users/ada"),
            Path::new("/Users"),
            Path::new("/Users/ada")
        )
        .is_err()
    );
}
