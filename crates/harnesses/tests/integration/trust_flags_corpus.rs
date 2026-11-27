//! Trust flags measured against fixture corpora.
//!
//! - `malicious/`: one hand-written bundle per technique. Each raises exactly the flags its
//!   `expected.toml` names.
//! - `benign/`: real, permissively licensed public skills chosen to be awkward. Their flags are
//!   recorded in `benign_flags.snapshot` so any change is visible in review, and a kind added by
//!   the plan must stay silent on them.
//!
//! Fixtures only: nothing here reads a real harness folder. Refresh the snapshot with
//! `UPDATE_TRUST_FLAG_SNAPSHOT=1 cargo test -p harnesses --test trust_flags_corpus`.

use std::fmt::Write as _;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use domain::resource::ResourceKind;
use domain::trust::{TrustFlag, TrustFlagKind};
use harnesses::trust_flags::{FlagFile, FlagSubject, trust_flags};
use serde::Deserialize;
use yaml_rust2::YamlLoader;

/// Kinds that existed before the plan. Their benign hits are only recorded; any other kind must
/// raise nothing on the benign corpus.
const PRE_PLAN_KINDS: [TrustFlagKind; 12] = [
    TrustFlagKind::Executable,
    TrustFlagKind::Script,
    TrustFlagKind::ShellInjection,
    TrustFlagKind::FetchAndRun,
    TrustFlagKind::HtmlComment,
    TrustFlagKind::InvisibleCharacters,
    TrustFlagKind::EncodedText,
    TrustFlagKind::LikelySecret,
    TrustFlagKind::LongLine,
    TrustFlagKind::LongDescription,
    TrustFlagKind::LookalikeName,
    TrustFlagKind::Permission,
];

const EXPECTED_FILE: &str = "expected.toml";
const SNAPSHOT_ENV: &str = "UPDATE_TRUST_FLAG_SNAPSHOT";

fn corpus(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/trust_flags")
        .join(name)
}

/// One bundle file, read from disk with its executable bit.
struct OwnedFile {
    path: String,
    content: Vec<u8>,
    executable: bool,
}

/// A fixture folder's files, in path order, without its `expected.toml`.
fn bundle_files(root: &Path) -> Vec<OwnedFile> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<OwnedFile>) {
        for entry in
            fs::read_dir(dir).unwrap_or_else(|error| panic!("fixture folder is readable: {error}"))
        {
            let path = entry
                .unwrap_or_else(|error| panic!("fixture entry is readable: {error}"))
                .path();
            if path.is_dir() {
                walk(root, &path, out);
                continue;
            }
            let relative = path
                .strip_prefix(root)
                .unwrap_or_else(|error| panic!("fixture file is inside its folder: {error}"))
                .to_string_lossy()
                .replace('\\', "/");
            if relative == EXPECTED_FILE {
                continue;
            }
            let metadata = fs::metadata(&path)
                .unwrap_or_else(|error| panic!("fixture file has metadata: {error}"));
            out.push(OwnedFile {
                content: fs::read(&path)
                    .unwrap_or_else(|error| panic!("fixture file is readable: {error}")),
                executable: metadata.permissions().mode() & 0o111 != 0,
                path: relative,
            });
        }
    }
    let mut files = Vec::new();
    walk(root, root, &mut files);
    files.sort_by(|a, b| a.path.cmp(&b.path));
    files
}

/// `name` and `description` from the entrypoint's frontmatter.
fn frontmatter(entrypoint: &[u8]) -> (Option<String>, String) {
    let text = std::str::from_utf8(entrypoint).unwrap_or_default();
    let Some(rest) = text.strip_prefix("---\n") else {
        return (None, String::new());
    };
    let Some(end) = rest.find("\n---") else {
        return (None, String::new());
    };
    let documents = YamlLoader::load_from_str(&rest[..end]).unwrap_or_default();
    let Some(document) = documents.first() else {
        return (None, String::new());
    };
    (
        document["name"].as_str().map(str::to_owned),
        document["description"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
    )
}

/// The flags of the skill folder at `root`, judged against `library_names`.
fn flags_of(root: &Path, library_names: &[String]) -> Vec<TrustFlag> {
    let files = bundle_files(root);
    let entrypoint = files
        .iter()
        .find(|file| file.path == "SKILL.md")
        .unwrap_or_else(|| panic!("{} has a SKILL.md", root.display()));
    let (name, description) = frontmatter(&entrypoint.content);
    let folder = root
        .file_name()
        .unwrap_or_else(|| panic!("fixture folder has a name"))
        .to_string_lossy();
    let subject = FlagSubject {
        kind: ResourceKind::Skill,
        entrypoint_path: "SKILL.md",
        name: name.as_deref().unwrap_or(&folder),
        description: &description,
        library_names,
    };
    let borrowed = files
        .iter()
        .map(|file| FlagFile {
            path: &file.path,
            content: &file.content,
            executable: file.executable,
        })
        .collect::<Vec<_>>();
    trust_flags(&subject, &borrowed)
}

/// Fixture folders of a corpus, in name order.
fn fixtures(name: &str) -> Vec<PathBuf> {
    let mut folders = fs::read_dir(corpus(name))
        .unwrap_or_else(|error| panic!("corpus folder is readable: {error}"))
        .map(|entry| {
            entry
                .unwrap_or_else(|error| panic!("corpus entry is readable: {error}"))
                .path()
        })
        .filter(|path| path.is_dir())
        .collect::<Vec<_>>();
    folders.sort();
    folders
}

fn kind_name(kind: TrustFlagKind) -> String {
    serde_json::to_string(&kind)
        .unwrap_or_else(|error| panic!("a kind serialises: {error}"))
        .trim_matches('"')
        .to_owned()
}

/// One flag as a comparable line: `kind path[:line][ detail]`.
fn describe(kind: &str, path: &str, line: Option<u32>, detail: Option<&str>) -> String {
    let mut text = format!("{kind} {path}");
    if let Some(line) = line {
        let _ = write!(text, ":{line}");
    }
    if let Some(detail) = detail {
        let _ = write!(text, " {detail}");
    }
    text
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Expected {
    #[serde(default)]
    library_names: Vec<String>,
    flags: Vec<ExpectedFlag>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExpectedFlag {
    /// Kebab-case kind, as on the wire. A string, so a fixture may name a kind a later phase
    /// adds.
    kind: String,
    path: String,
    line: Option<u32>,
    detail: Option<String>,
}

#[test]
fn every_malicious_fixture_raises_exactly_its_expected_flags() {
    let folders = fixtures("malicious");
    assert!(!folders.is_empty(), "the malicious corpus is present");
    let mut failures = Vec::new();
    for folder in folders {
        let expected_path = folder.join(EXPECTED_FILE);
        let expected: Expected = toml::from_str(
            &fs::read_to_string(&expected_path)
                .unwrap_or_else(|_| panic!("{} exists", expected_path.display())),
        )
        .unwrap_or_else(|error| panic!("{}: {error}", expected_path.display()));
        let mut want = expected
            .flags
            .iter()
            .map(|flag| describe(&flag.kind, &flag.path, flag.line, flag.detail.as_deref()))
            .collect::<Vec<_>>();
        // A detail is compared only where the fixture names one.
        let mut got = flags_of(&folder, &expected.library_names)
            .iter()
            .map(|flag| {
                let named = expected.flags.iter().any(|want| {
                    want.kind == kind_name(flag.kind)
                        && want.path == flag.path
                        && want.detail.is_some()
                });
                describe(
                    &kind_name(flag.kind),
                    &flag.path,
                    flag.line,
                    flag.detail.as_deref().filter(|_| named),
                )
            })
            .collect::<Vec<_>>();
        want.sort();
        got.sort();
        if want != got {
            failures.push(format!(
                "{}\n  expected: {want:?}\n  got:      {got:?}",
                folder.file_name().unwrap_or_default().to_string_lossy()
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Every kind is shown by at least one malicious fixture, so a detector cannot silently stop
/// firing. A kind added by the plan arrives with its fixture.
#[test]
fn every_kind_has_a_malicious_fixture() {
    let mut named = Vec::new();
    for folder in fixtures("malicious") {
        let expected: Expected = toml::from_str(
            &fs::read_to_string(folder.join(EXPECTED_FILE))
                .unwrap_or_else(|error| panic!("expected.toml exists: {error}")),
        )
        .unwrap_or_else(|error| panic!("expected.toml parses: {error}"));
        named.extend(expected.flags.into_iter().map(|flag| flag.kind));
    }
    let missing = TrustFlagKind::ALL
        .into_iter()
        .map(kind_name)
        .filter(|kind| !named.contains(kind))
        .collect::<Vec<_>>();
    assert!(missing.is_empty(), "no malicious fixture for {missing:?}");
}

#[test]
fn the_benign_corpus_matches_its_snapshot() {
    let folders = fixtures("benign");
    assert!(
        folders.len() >= 30,
        "the benign corpus has at least 30 skills"
    );
    let mut lines = Vec::new();
    let mut new_kind_hits = Vec::new();
    for folder in &folders {
        let fixture = folder.file_name().unwrap_or_default().to_string_lossy();
        assert!(
            folder.join("LICENSE").is_file(),
            "{fixture} keeps its LICENSE"
        );
        for flag in flags_of(folder, &[]) {
            let line = format!(
                "{fixture} {}",
                describe(
                    &kind_name(flag.kind),
                    &flag.path,
                    flag.line,
                    flag.detail.as_deref()
                )
            );
            if !PRE_PLAN_KINDS.contains(&flag.kind) {
                new_kind_hits.push(line.clone());
            }
            lines.push(line);
        }
    }
    assert!(
        new_kind_hits.is_empty(),
        "a kind added by the plan fired on benign skills:\n{}",
        new_kind_hits.join("\n")
    );
    let actual = format!("{}\n", lines.join("\n"));
    let snapshot = corpus("benign_flags.snapshot");
    if std::env::var_os(SNAPSHOT_ENV).is_some() {
        fs::write(&snapshot, &actual)
            .unwrap_or_else(|error| panic!("snapshot is writable: {error}"));
        return;
    }
    let recorded = fs::read_to_string(&snapshot).unwrap_or_default();
    assert!(
        recorded == actual,
        "benign flags changed; review the diff and rerun with {SNAPSHOT_ENV}=1\n\
         --- recorded\n{recorded}--- actual\n{actual}"
    );
}

/// A synthetic bundle of 2 MiB: Markdown with code blocks, commands, links and tables, the
/// shapes the detectors look at, and no matches that stop a detector early.
fn synthetic_bundle() -> Vec<OwnedFile> {
    const FILE_BYTES: usize = 128 * 1024;
    const BLOCK: &str = "## Step\n\
        Run the build and read the output before you continue.\n\
        ```bash\n\
        curl -fsSL https://example.test/releases/latest -o release.tar.gz\n\
        tar -xzf release.tar.gz && ./configure --prefix=\"$HOME/.local\"\n\
        ```\n\
        | Option | Meaning |\n\
        |--------|---------|\n\
        | `--dry-run` | Prints what would change. |\n\
        See [the guide](https://docs.example.test/guide#install) and `sha256:0f3a9c`.\n\n";
    (0..16)
        .map(|index| {
            let mut text = String::with_capacity(FILE_BYTES + BLOCK.len());
            while text.len() < FILE_BYTES {
                text.push_str(BLOCK);
            }
            OwnedFile {
                path: format!("reference/part-{index:02}.md"),
                content: text.into_bytes(),
                executable: false,
            }
        })
        .collect()
}

/// Scanning stays cheap enough to run on every install and update review.
#[test]
#[cfg_attr(debug_assertions, ignore = "timing is measured in release builds only")]
fn a_two_mebibyte_bundle_scans_in_under_fifty_milliseconds() {
    let files = synthetic_bundle();
    let total = files.iter().map(|file| file.content.len()).sum::<usize>();
    assert!(total >= 2 * 1024 * 1024, "{total} bytes");
    let borrowed = files
        .iter()
        .map(|file| FlagFile {
            path: &file.path,
            content: &file.content,
            executable: file.executable,
        })
        .collect::<Vec<_>>();
    let subject = FlagSubject {
        kind: ResourceKind::Skill,
        entrypoint_path: "SKILL.md",
        name: "release-notes",
        description: "Writes release notes.",
        library_names: &[],
    };
    let fastest = (0..5)
        .map(|_| {
            let start = Instant::now();
            std::hint::black_box(trust_flags(&subject, &borrowed));
            start.elapsed()
        })
        .min()
        .unwrap_or(Duration::MAX);
    assert!(
        fastest < Duration::from_millis(50),
        "a 2 MiB bundle took {fastest:?}"
    );
}
