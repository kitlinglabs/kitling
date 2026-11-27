//! The Kitling catalog end to end with test keys and an in-memory transport: no test reaches
//! the network, and no key here is a real one.

use super::*;
use crate::library::LibraryRuntime;
use crate::outcomes::LibraryMutationUpdate;
use domain::catalog::{CatalogCategory, public_key_of, sign_catalog};
use domain::upstream::{CommitId, UpstreamFile, UpstreamPin, UpstreamSource};
use engine::commands::{CommandResult, LibraryCommand};
use engine::install_preview::{InstallDecision, ReviewedInstall};
use engine::mutations::{LibraryMutation, MutationOutcome};
use engine::upstream::ReviewedMember;
use flate2::{Compression, write::GzEncoder};
use harnesses::{configuration::HarnessConfiguration, inventory::HarnessEnvironment};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::{BufRead as _, BufReader, Write as _};
use std::net::TcpListener;
use std::path::Path;
use storage::library_location::resolve_library_location;

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Fixed test seeds. Test keys only: production keys are generated and kept offline.
const PRIMARY_TEST_SEED: [u8; 32] = [0x11; 32];
const BACKUP_TEST_SEED: [u8; 32] = [0x22; 32];
const STRANGER_TEST_SEED: [u8; 32] = [0x33; 32];

const URL: &str = "https://catalog.test/kitling-catalog.json";
const REPOSITORY: &str = "https://github.com/acme/skills";
const NOTES_V1: &str =
    "---\nname: release-notes\ndescription: Writes release notes.\n---\n# Notes\n";
const NOTES_V2: &str =
    "---\nname: release-notes\ndescription: Writes release notes.\n---\n# Notes, better\n";

fn test_keys() -> CatalogKeys {
    CatalogKeys {
        primary: public_key_of(&PRIMARY_TEST_SEED).ok(),
        backup: public_key_of(&BACKUP_TEST_SEED).ok(),
    }
}

fn commit(fill: char) -> String {
    fill.to_string().repeat(40)
}

/// The files of the pick at one version, as the archive holds them under `skills/notes`.
fn pick_files(content: &str) -> Vec<UpstreamFile> {
    vec![UpstreamFile {
        path: "SKILL.md".into(),
        content: content.as_bytes().to_vec(),
        executable: false,
    }]
}

fn digest_of(fill: char, content: &str) -> Result<String, Box<dyn std::error::Error>> {
    Ok(
        UpstreamSnapshot::new(CommitId::parse(&commit(fill))?, pick_files(content))?
            .upstream_digest
            .as_str()
            .to_owned(),
    )
}

/// A catalog listing the pick at `fill` with `digest`, or no pick at all.
fn catalog_json(sequence: u64, pick: Option<(char, &str)>) -> String {
    let entries = pick.map_or_else(Vec::new, |(fill, digest)| {
        vec![serde_json::json!({
            "id": "release-notes",
            "name": "Release notes",
            "summary": "Writes release notes from merged changes.",
            "category": "writing",
            "source": REPOSITORY,
            "path": "skills/notes",
            "commit": commit(fill),
            "upstreamDigest": digest,
            "licence": "MIT",
            "reviewed": "2026-10-30"
        })]
    });
    serde_json::json!({ "sequence": sequence, "published": "2026-10-31", "entries": entries })
        .to_string()
}

fn signed(payload: &str, seed: &[u8; 32]) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    Ok(sign_catalog(payload, seed)?)
}

/// A GitHub-style tarball of the repository at one commit.
fn tarball(fill: char, files: &[(&str, &[u8], Option<&str>)]) -> Result<Vec<u8>, std::io::Error> {
    let mut builder = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
    let root = format!("skills-{}", commit(fill));
    for (path, content, link) in files {
        let mut header = tar::Header::new_gnu();
        header.set_mode(0o644);
        if let Some(target) = link {
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_size(0);
            builder.append_link(&mut header, format!("{root}/{path}"), target)?;
        } else {
            header.set_size(content.len() as u64);
            builder.append_data(&mut header, format!("{root}/{path}"), *content)?;
        }
    }
    let mut encoder = builder.into_inner()?;
    encoder.flush()?;
    encoder.finish()
}

fn archive_at(fill: char) -> String {
    format!(
        "https://codeload.github.com/acme/skills/tar.gz/{}",
        commit(fill)
    )
}

/// Serves fixed bytes per URL and records every request; anything else is offline.
#[derive(Default)]
struct FakeTransport {
    responses: Mutex<HashMap<String, Vec<u8>>>,
    requests: Mutex<Vec<String>>,
}

impl FakeTransport {
    fn serve(&self, url: &str, bytes: Vec<u8>) {
        self.responses
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(url.to_owned(), bytes);
    }

    fn requests(&self) -> Vec<String> {
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl CatalogTransport for FakeTransport {
    fn open(&self, url: &str, _: FetchLimits) -> Result<Box<dyn Read + Send>, FetchError> {
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(url.to_owned());
        self.responses
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(url)
            .cloned()
            .map(|bytes| Box::new(std::io::Cursor::new(bytes)) as Box<dyn Read + Send>)
            .ok_or_else(|| FetchError::Offline("no route".into()))
    }
}

fn config(bundled: Vec<u8>, directory: Option<PathBuf>) -> CatalogConfig {
    CatalogConfig {
        keys: test_keys(),
        bundled,
        directory,
        url: URL.to_owned(),
    }
}

/// Every source the Library holds.
fn sources_of(runtime: &LibraryRuntime) -> Result<Vec<UpstreamSource>, Box<dyn std::error::Error>> {
    Ok(crate::sources::source_statuses(runtime)?
        .into_iter()
        .map(|status| status.source)
        .collect())
}

struct Library {
    _root: tempfile::TempDir,
    runtime: LibraryRuntime,
}

/// What an update check of every installed source finds in `catalog`: (installed, offered).
fn offered(
    library: &Library,
    catalog: &KitlingCatalog,
) -> Result<Vec<(UpstreamPin, UpstreamPin)>, Box<dyn std::error::Error>> {
    let current = catalog.current();
    let access = crate::sources::UpdateAccess {
        catalog: Some(&current),
        ..crate::sources::UpdateAccess::default()
    };
    let never = std::sync::atomic::AtomicBool::new(false);
    let mut found = Vec::new();
    for status in crate::sources::source_statuses(&library.runtime)? {
        if let Ok(Some(pin)) = crate::sources::check_source(
            &library.runtime,
            access,
            &status,
            1,
            crate::git::sources::Caller::app(&never),
        )? {
            found.push((status.source.pin.clone(), pin));
        }
    }
    Ok(found)
}

fn library() -> Result<Library, Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let library = root.path().join("library");
    let home = root.path().join("home");
    std::fs::create_dir_all(&library)?;
    std::fs::create_dir_all(&home)?;
    let runtime = LibraryRuntime::open(
        resolve_library_location(&library)?,
        HarnessConfiguration::default(),
        HarnessEnvironment::for_home(&home),
    )?;
    Ok(Library {
        _root: root,
        runtime,
    })
}

/// The reviewed install of a pick, the way the Install sheet builds it: download, preview, and
/// answer every decision (none for this pick).
fn reviewed_install(
    library: &Library,
    transport: &dyn CatalogTransport,
    entry: &CatalogEntry,
) -> Result<LibraryMutation, Box<dyn std::error::Error>> {
    let snapshot = download_pick(transport, entry)?;
    let preview =
        crate::sources::preview_install(&library.runtime, &entry.source_kind(), &snapshot, None)?;
    let members = preview
        .members
        .into_iter()
        .map(|member| {
            let preview = member.preview.map_err(|refusal| refusal.to_string())?;
            let declined = preview
                .decisions
                .iter()
                .flat_map(InstallDecision::approvals)
                .collect();
            Ok(ReviewedMember {
                upstream_path: member.upstream_path,
                review: ReviewedInstall {
                    bundle_digest: Some(preview.bundle_digest),
                    declined,
                    ..ReviewedInstall::default()
                },
                // A taken name keeps the user's own, as Keep yours would.
                choice: if preview.name_taken {
                    engine::upstream::MemberChoice::Skip
                } else {
                    engine::upstream::MemberChoice::Install
                },
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(crate::sources::install_from_upstream(
        &entry.source_kind(),
        &snapshot,
        members,
        None,
        None,
    ))
}

/// Renames every installed skill still called "release-notes", as the user could, so another
/// pick holding it installs under its own name.
fn rename_installed(library: &Library) -> Result<(), Box<dyn std::error::Error>> {
    use engine::commands::CommandResult;
    for status in crate::sources::source_statuses(&library.runtime)? {
        for member in status.members {
            let generation = library.runtime.coordinator().current_generation()?;
            let CommandResult::Resource { detail } =
                library.runtime.execute(LibraryCommand::ReadResource {
                    generation,
                    resource_id: member.resource_id.clone(),
                })?
            else {
                return Err("the skill was not read".into());
            };
            if detail.resource.name != "release-notes" {
                continue;
            }
            let generation = library.runtime.coordinator().current_generation()?;
            library.runtime.execute(LibraryCommand::Mutate {
                generation,
                mutation: LibraryMutation::UpdateResource {
                    input: domain::inputs::UpdateResourceInput {
                        id: member.resource_id,
                        name: format!("release-notes-{}", status.source.id),
                        description: detail.resource.description.clone(),
                        content: detail.resource.entrypoint_content.clone(),
                        tags: detail.resource.tags.clone(),
                        invocation_policy: detail.resource.invocation_policy,
                    },
                    precondition: detail.precondition(),
                },
            })?;
        }
    }
    Ok(())
}

fn install(
    library: &Library,
    transport: &dyn CatalogTransport,
    entry: &CatalogEntry,
) -> Result<(), Box<dyn std::error::Error>> {
    let mutation = reviewed_install(library, transport, entry)?;
    let generation = library.runtime.coordinator().current_generation()?;
    let result = library.runtime.execute(LibraryCommand::Mutate {
        generation,
        mutation,
    })?;
    let CommandResult::Mutation {
        outcome: MutationOutcome::UpstreamCommitted { .. },
        ..
    } = result
    else {
        return Err("the pick did not install".into());
    };
    Ok(())
}

/// A transport serving the pick's archive at `a` (version 1) and `b` (version 2).
fn repository() -> Result<FakeTransport, Box<dyn std::error::Error>> {
    let transport = FakeTransport::default();
    for (fill, content) in [('a', NOTES_V1), ('b', NOTES_V2)] {
        transport.serve(
            &archive_at(fill),
            tarball(
                fill,
                &[
                    ("README.md", b"# Skills\n", None),
                    ("skills/notes/SKILL.md", content.as_bytes(), None),
                ],
            )?,
        );
    }
    Ok(transport)
}

fn entry(catalog: &KitlingCatalog) -> Result<CatalogEntry, Box<dyn std::error::Error>> {
    Ok(catalog
        .current()
        .entries
        .first()
        .cloned()
        .ok_or("the catalog lists no pick")?)
}

#[test]
fn a_bundled_catalog_loads_offline() -> TestResult {
    let digest = digest_of('a', NOTES_V1)?;
    let catalog = KitlingCatalog::open(config(
        signed(&catalog_json(5, Some(('a', &digest))), &PRIMARY_TEST_SEED)?,
        None,
    ));
    let current = catalog.current();
    assert_eq!(current.sequence, 5);
    assert_eq!(
        current
            .in_category(CatalogCategory::Writing)
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>(),
        vec!["Release notes"]
    );

    // The catalog shipped in this repository is unsigned and the production keys are
    // placeholders: the app shows an empty catalog and never fails.
    let shipped = KitlingCatalog::open(CatalogConfig::production(None));
    assert!(shipped.current().entries.is_empty());
    Ok(())
}

/// No key could accept an answer, so nothing is asked: the page never reports the placeholder
/// host as "Offline".
#[test]
fn a_catalog_with_no_keys_never_fetches() -> TestResult {
    let transport = FakeTransport::default();
    let catalog = KitlingCatalog::open(CatalogConfig {
        keys: CatalogKeys {
            primary: None,
            backup: None,
        },
        bundled: BUNDLED_CATALOG.to_vec(),
        directory: None,
        url: URL.to_owned(),
    });
    assert_eq!(catalog.refresh(&transport)?, RefreshOutcome::Ignored);
    assert!(transport.requests().is_empty(), "no request was made");
    Ok(())
}

/// A release needs both keys, a real https host, and a bundled catalog those keys accept that
/// lists at least one pick.
#[test]
fn a_release_needs_keys_a_real_host_and_signed_picks() -> TestResult {
    let digest = digest_of('a', NOTES_V1)?;
    let ready = CatalogConfig {
        keys: test_keys(),
        bundled: signed(&catalog_json(1, Some(('a', &digest))), &PRIMARY_TEST_SEED)?,
        directory: None,
        url: "https://catalog.kitling.dev/v1/kitling-catalog.json".to_owned(),
    };
    assert_eq!(release_problems(&ready), Vec::new());

    let one_key = CatalogConfig {
        keys: CatalogKeys {
            backup: None,
            ..test_keys()
        },
        ..ready.clone()
    };
    assert_eq!(
        release_problems(&one_key),
        vec![ReleaseProblem::MissingKeys]
    );

    for url in [
        "https://catalog.kitling.invalid/v1/kitling-catalog.json",
        "https://catalog.test/kitling-catalog.json",
        "http://catalog.kitling.dev/kitling-catalog.json",
        "https:///kitling-catalog.json",
    ] {
        let placeholder = CatalogConfig {
            url: url.to_owned(),
            ..ready.clone()
        };
        assert_eq!(
            release_problems(&placeholder),
            vec![ReleaseProblem::PlaceholderHost],
            "{url}"
        );
    }

    let empty = CatalogConfig {
        bundled: signed(&catalog_json(1, None), &PRIMARY_TEST_SEED)?,
        ..ready.clone()
    };
    assert_eq!(release_problems(&empty), vec![ReleaseProblem::EmptyCatalog]);

    let stranger = CatalogConfig {
        bundled: signed(&catalog_json(1, Some(('a', &digest))), &STRANGER_TEST_SEED)?,
        ..ready
    };
    assert_eq!(
        release_problems(&stranger),
        vec![ReleaseProblem::UnsignedCatalog]
    );
    Ok(())
}

#[test]
fn a_badly_signed_or_older_catalog_is_ignored() -> TestResult {
    let directory = tempfile::tempdir()?;
    let digest = digest_of('a', NOTES_V1)?;
    let bundled = signed(&catalog_json(5, Some(('a', &digest))), &PRIMARY_TEST_SEED)?;
    let catalog = KitlingCatalog::open(config(bundled, Some(directory.path().to_path_buf())));
    let transport = FakeTransport::default();

    transport.serve(URL, signed(&catalog_json(9, None), &STRANGER_TEST_SEED)?);
    assert_eq!(catalog.refresh(&transport)?, RefreshOutcome::Ignored);
    let mut tampered: serde_json::Value =
        serde_json::from_slice(&signed(&catalog_json(9, None), &PRIMARY_TEST_SEED)?)?;
    tampered["payload"] = serde_json::Value::String(catalog_json(10, None));
    transport.serve(URL, tampered.to_string().into_bytes());
    assert_eq!(catalog.refresh(&transport)?, RefreshOutcome::Ignored);
    transport.serve(URL, signed(&catalog_json(4, None), &PRIMARY_TEST_SEED)?);
    assert_eq!(
        catalog.refresh(&transport)?,
        RefreshOutcome::Ignored,
        "a replayed older catalog cannot roll entries back"
    );
    assert_eq!(catalog.current().sequence, 5);
    assert_eq!(catalog.current().entries.len(), 1);
    assert!(
        !directory.path().join(SAVED_CATALOG_FILE).exists(),
        "nothing ignored is saved"
    );

    // An older catalog planted in the saved slot is ignored at the next launch too.
    std::fs::write(
        directory.path().join(SAVED_CATALOG_FILE),
        signed(&catalog_json(3, None), &PRIMARY_TEST_SEED)?,
    )?;
    let bundled = signed(&catalog_json(5, Some(('a', &digest))), &PRIMARY_TEST_SEED)?;
    let reopened = KitlingCatalog::open(config(bundled, Some(directory.path().to_path_buf())));
    assert_eq!(reopened.current().sequence, 5);
    Ok(())
}

/// A catalog over the size cap is refused unread and ignored, like a badly signed one (the
/// host answered; what it sent is not a catalog Kitling accepts): the current catalog stays,
/// and no refresh failure shows.
#[test]
fn an_oversized_catalog_is_refused() -> TestResult {
    let digest = digest_of('a', NOTES_V1)?;
    let bundled = signed(&catalog_json(5, Some(('a', &digest))), &PRIMARY_TEST_SEED)?;
    let catalog = KitlingCatalog::open(config(bundled, None));
    let transport = FakeTransport::default();
    transport.serve(URL, vec![b' '; usize::try_from(MAX_CATALOG_BYTES)? + 1]);
    assert_eq!(catalog.refresh(&transport)?, RefreshOutcome::Ignored);
    assert_eq!(catalog.current().sequence, 5);
    Ok(())
}

/// [`read_capped`] reads everything up to its cap and refuses anything longer.
#[test]
fn read_capped_refuses_more_than_its_cap() -> TestResult {
    assert_eq!(read_capped(&b"abc"[..], 3)?, b"abc");
    assert_eq!(read_capped(&b""[..], 0)?, b"");
    let over = read_capped(&b"abcd"[..], 3).err().ok_or("over the cap")?;
    assert_eq!(over.kind(), std::io::ErrorKind::InvalidData);
    assert!(OverCap::is(&over), "told apart from a failed read");
    assert!(!OverCap::is(&std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        "a failed read"
    )));
    Ok(())
}

#[test]
fn a_corrupt_saved_catalog_does_not_lower_the_floor() -> TestResult {
    let directory = tempfile::tempdir()?;
    let bundled = || signed(&catalog_json(5, None), &PRIMARY_TEST_SEED);
    let catalog = KitlingCatalog::open(config(bundled()?, Some(directory.path().to_path_buf())));
    let transport = FakeTransport::default();
    transport.serve(URL, signed(&catalog_json(7, None), &PRIMARY_TEST_SEED)?);
    assert_eq!(catalog.refresh(&transport)?, RefreshOutcome::Updated);

    std::fs::write(directory.path().join(SAVED_CATALOG_FILE), b"{ damaged")?;
    let reopened = KitlingCatalog::open(config(bundled()?, Some(directory.path().to_path_buf())));
    assert_eq!(reopened.current().sequence, 5, "the bundled catalog shows");
    transport.serve(URL, signed(&catalog_json(6, None), &PRIMARY_TEST_SEED)?);
    assert_eq!(
        reopened.refresh(&transport)?,
        RefreshOutcome::Ignored,
        "a replay above the bundled catalog but below the high-water mark is refused"
    );
    assert_eq!(reopened.current().sequence, 5);
    Ok(())
}

#[test]
fn a_catalog_signed_by_the_primary_or_backup_key_is_accepted_and_saved() -> TestResult {
    let directory = tempfile::tempdir()?;
    let catalog = KitlingCatalog::open(config(
        signed(&catalog_json(1, None), &PRIMARY_TEST_SEED)?,
        Some(directory.path().to_path_buf()),
    ));
    let transport = FakeTransport::default();
    transport.serve(URL, signed(&catalog_json(2, None), &PRIMARY_TEST_SEED)?);
    assert_eq!(catalog.refresh(&transport)?, RefreshOutcome::Updated);
    assert_eq!(catalog.refresh(&transport)?, RefreshOutcome::Unchanged);
    transport.serve(URL, signed(&catalog_json(3, None), &BACKUP_TEST_SEED)?);
    assert_eq!(catalog.refresh(&transport)?, RefreshOutcome::Updated);

    let reopened = KitlingCatalog::open(config(
        signed(&catalog_json(1, None), &PRIMARY_TEST_SEED)?,
        Some(directory.path().to_path_buf()),
    ));
    assert_eq!(reopened.current().sequence, 3, "the saved catalog shows");

    let offline = FakeTransport::default();
    assert!(matches!(
        reopened.refresh(&offline),
        Err(RefreshError::Fetch(FetchError::Offline(_)))
    ));
    assert_eq!(reopened.current().sequence, 3, "offline keeps it");
    Ok(())
}

#[test]
fn an_archive_that_does_not_match_its_digest_installs_nothing() -> TestResult {
    let library = library()?;
    // Kitling reviewed version 1, but the archive at that commit now holds version 2.
    let digest = digest_of('a', NOTES_V1)?;
    let catalog = KitlingCatalog::open(config(
        signed(&catalog_json(1, Some(('a', &digest))), &PRIMARY_TEST_SEED)?,
        None,
    ));
    let transport = FakeTransport::default();
    transport.serve(
        &archive_at('a'),
        tarball('a', &[("skills/notes/SKILL.md", NOTES_V2.as_bytes(), None)])?,
    );
    let entry = entry(&catalog)?;
    assert_eq!(
        download_pick(&transport, &entry),
        Err(PickError::DigestMismatch)
    );
    assert!(install(&library, &transport, &entry).is_err());
    assert!(
        sources_of(&library.runtime)?.is_empty(),
        "nothing was installed"
    );
    Ok(())
}

#[test]
fn a_newer_catalog_moving_a_pin_produces_one_review_and_upstream_commits_produce_none() -> TestResult
{
    let library = library()?;
    let transport = repository()?;
    let v1 = digest_of('a', NOTES_V1)?;
    let v2 = digest_of('b', NOTES_V2)?;
    let catalog = KitlingCatalog::open(config(
        signed(&catalog_json(1, Some(('a', &v1))), &PRIMARY_TEST_SEED)?,
        None,
    ));
    install(&library, &transport, &entry(&catalog)?)?;
    let installed = sources_of(&library.runtime)?;
    assert_eq!(installed.len(), 1);
    assert_eq!(
        installed[0].kind,
        entry(&catalog)?.source_kind(),
        "the source is the catalog entry"
    );

    // The repository has a newer commit (`b`), but Kitling has not reviewed it.
    let before = transport.requests().len();
    transport.serve(
        URL,
        signed(&catalog_json(1, Some(('a', &v1))), &PRIMARY_TEST_SEED)?,
    );
    assert_eq!(catalog.refresh(&transport)?, RefreshOutcome::Unchanged);
    assert!(offered(&library, &catalog)?.is_empty());
    assert_eq!(
        transport.requests()[before..],
        [URL.to_owned()],
        "an update check reads the catalog only, never the repository"
    );

    transport.serve(
        URL,
        signed(&catalog_json(2, Some(('b', &v2))), &PRIMARY_TEST_SEED)?,
    );
    assert_eq!(catalog.refresh(&transport)?, RefreshOutcome::Updated);
    let updates = offered(&library, &catalog)?;
    assert_eq!(updates.len(), 1, "exactly one review");
    assert_eq!(updates[0].1.commit.as_str(), commit('b'));
    assert_eq!(updates[0].0.commit.as_str(), commit('a'));
    Ok(())
}

#[test]
fn a_removed_entry_keeps_the_installed_copy() -> TestResult {
    let library = library()?;
    let transport = repository()?;
    let v1 = digest_of('a', NOTES_V1)?;
    let catalog = KitlingCatalog::open(config(
        signed(&catalog_json(1, Some(('a', &v1))), &PRIMARY_TEST_SEED)?,
        None,
    ));
    install(&library, &transport, &entry(&catalog)?)?;
    let before = sources_of(&library.runtime)?;

    transport.serve(URL, signed(&catalog_json(2, None), &PRIMARY_TEST_SEED)?);
    assert_eq!(catalog.refresh(&transport)?, RefreshOutcome::Updated);
    assert!(catalog.current().entries.is_empty());
    assert!(offered(&library, &catalog)?.is_empty());
    assert_eq!(
        sources_of(&library.runtime)?,
        before,
        "the installed pick is untouched"
    );
    Ok(())
}

#[test]
fn installing_a_pick_twice_is_refused_as_already_added() -> TestResult {
    let library = library()?;
    let transport = repository()?;
    let v1 = digest_of('a', NOTES_V1)?;
    let catalog = KitlingCatalog::open(config(
        signed(&catalog_json(1, Some(('a', &v1))), &PRIMARY_TEST_SEED)?,
        None,
    ));
    let entry = entry(&catalog)?;
    install(&library, &transport, &entry)?;
    let again = reviewed_install(&library, &transport, &entry)?;
    let LibraryMutationUpdate::Error(error) =
        crate::execution::writes::execute_library_mutation(library.runtime.coordinator(), again)
    else {
        return Err("a second install of the same pick committed".into());
    };
    assert_eq!(
        error
            .already_added()
            .map(|already| already.identity.as_str()),
        Some("Kitling catalog · release-notes")
    );
    assert_eq!(sources_of(&library.runtime)?.len(), 1);
    Ok(())
}

/// Environment for [`child_installs_a_pick`]: the marker a fake `git` writes if it ever runs.
const GIT_MARKER_ENV: &str = "KITLING_TEST_GIT_MARKER";
/// Environment for [`child_installs_a_pick`]: run `git` first (the negative control).
const RUN_GIT_ENV: &str = "KITLING_TEST_RUN_GIT";

/// Runs [`child_installs_a_pick`] in a child test process whose `PATH` holds only a fake `git`
/// that writes `marker` with shell builtins; returns whether the child passed.
fn run_child_with_fake_git(
    bin: &Path,
    marker: &Path,
    run_git: bool,
) -> Result<bool, Box<dyn std::error::Error>> {
    let mut command = std::process::Command::new(std::env::current_exe()?);
    command
        .args([
            "--exact",
            "catalog::tests::child_installs_a_pick",
            "--ignored",
            "--test-threads=1",
        ])
        .env("PATH", bin)
        .env(GIT_MARKER_ENV, marker);
    if run_git {
        command.env(RUN_GIT_ENV, "1");
    }
    let output = command.output()?;
    Ok(output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"))
}

#[test]
fn installing_a_pick_never_starts_git() -> TestResult {
    let scratch = tempfile::tempdir()?;
    let bin = scratch.path().join("bin");
    std::fs::create_dir(&bin)?;
    let fake_git = bin.join("git");
    // Builtins only: the restricted PATH has no `touch`.
    std::fs::write(
        &fake_git,
        "#!/bin/sh\n: > \"$KITLING_TEST_GIT_MARKER\"\nexit 1\n",
    )?;
    let mut permissions = std::fs::metadata(&fake_git)?.permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o755);
    std::fs::set_permissions(&fake_git, permissions)?;

    // Negative control: the same harness running `git` leaves the marker, so its absence
    // below means git never started.
    let control = scratch.path().join("control");
    assert!(
        run_child_with_fake_git(&bin, &control, true)?,
        "the control child ran"
    );
    assert!(
        control.exists(),
        "the fake git reports a run through the harness"
    );

    let marker = scratch.path().join("git-ran");
    assert!(
        run_child_with_fake_git(&bin, &marker, false)?,
        "the pick installed"
    );
    assert!(!marker.exists(), "installing a pick started git");
    Ok(())
}

/// Run by [`installing_a_pick_never_starts_git`] with only a fake `git` on `PATH`.
#[test]
#[ignore = "run by installing_a_pick_never_starts_git with a fake git on PATH"]
fn child_installs_a_pick() -> TestResult {
    if std::env::var_os(RUN_GIT_ENV).is_some() {
        let ran = std::process::Command::new("git")
            .arg("--version")
            .status()?;
        assert!(!ran.success(), "the fake git ran");
    }
    let library = library()?;
    let transport = repository()?;
    let v1 = digest_of('a', NOTES_V1)?;
    let catalog = KitlingCatalog::open(config(
        signed(&catalog_json(1, Some(('a', &v1))), &PRIMARY_TEST_SEED)?,
        None,
    ));
    install(&library, &transport, &entry(&catalog)?)?;
    assert_eq!(sources_of(&library.runtime)?.len(), 1);
    Ok(())
}

#[test]
fn archives_come_from_github_tarballs_of_the_pinned_commit_only() -> TestResult {
    let digest = digest_of('a', NOTES_V1)?;
    let payload = catalog_json(1, Some(('a', &digest)));
    let catalog = KitlingCatalog::open(config(signed(&payload, &PRIMARY_TEST_SEED)?, None));
    assert_eq!(archive_url(&entry(&catalog)?)?, archive_at('a'));
    for source in [
        "https://gitlab.com/acme/skills",
        "https://github.com/acme/skills/extra",
        "https://github.com/.acme/skills",
        "https://github.com/acme/-skills",
        "https://github.com/ac%2Fme/skills",
        "https://github.com/acme/sk~ills",
    ] {
        // Some are refused already when the catalog is signed or parsed.
        let Ok(bytes) = signed(&payload.replace(REPOSITORY, source), &PRIMARY_TEST_SEED) else {
            continue;
        };
        let elsewhere = KitlingCatalog::open(config(bytes, None));
        assert!(
            matches!(
                archive_url(&entry(&elsewhere)?),
                Err(PickError::UnsupportedHost(_))
            ),
            "{source}"
        );
    }
    Ok(())
}

#[test]
fn source_statuses_read_every_page() -> TestResult {
    let library = library()?;
    let transport = repository()?;
    let v1 = digest_of('a', NOTES_V1)?;
    let one = catalog_json(1, Some(('a', &v1)));
    let two = one.replace("\"release-notes\"", "\"release-notes-2\"");
    for payload in [one, two] {
        let catalog = KitlingCatalog::open(config(signed(&payload, &PRIMARY_TEST_SEED)?, None));
        install(&library, &transport, &entry(&catalog)?)?;
        // Both picks hold the same skill: the first is renamed so the second's name is free.
        rename_installed(&library)?;
    }
    assert_eq!(
        crate::sources::statuses_in_pages(&library.runtime, 1)?.len(),
        2,
        "two pages of one"
    );
    assert_eq!(sources_of(&library.runtime)?.len(), 2);
    Ok(())
}

/// A pick follows the same update path as a git source: a newer catalog moving its pin is
/// offered by the update check (reading the catalog only, never the pick's repository), at
/// most one notification a day; skipping stops the offer; taking it reads the pinned archive
/// and moves the pin and the Library copy through `ResolveUpstream`.
#[test]
#[allow(clippy::too_many_lines)] // Offered, notified, skipped, then taken, in one Library.
fn a_moved_pick_is_offered_then_skipped_or_taken() -> TestResult {
    use crate::git::sources::Caller;
    use crate::sources::{
        UpdateAccess, check_source, read_update, record_update_check, resolve_update,
        source_statuses,
    };
    use engine::upstream::{UpdateCheckWrite, resolutions, sources_to_notify};
    use std::sync::atomic::AtomicBool;

    let library = library()?;
    let transport = repository()?;
    let v1 = digest_of('a', NOTES_V1)?;
    let v2 = digest_of('b', NOTES_V2)?;
    let catalog = KitlingCatalog::open(config(
        signed(&catalog_json(1, Some(('a', &v1))), &PRIMARY_TEST_SEED)?,
        None,
    ));
    install(&library, &transport, &entry(&catalog)?)?;
    let check = |now_ms: i64| -> Result<_, Box<dyn std::error::Error>> {
        let current = catalog.current();
        let access = UpdateAccess {
            git: None,
            catalog: Some(&current),
            transport: Some(&transport),
        };
        let status = source_statuses(&library.runtime)?
            .into_iter()
            .next()
            .ok_or("no source")?;
        Ok(check_source(
            &library.runtime,
            access,
            &status,
            now_ms,
            Caller::app(&AtomicBool::new(false)),
        )?)
    };
    assert_eq!(check(1)?, Ok(None), "the catalog has not moved the pin");

    transport.serve(
        URL,
        signed(&catalog_json(2, Some(('b', &v2))), &PRIMARY_TEST_SEED)?,
    );
    assert_eq!(catalog.refresh(&transport)?, RefreshOutcome::Updated);
    let before = transport.requests().len();
    let offered = check(2)?
        .map_err(|failure| failure.message)?
        .ok_or("the moved pin is offered")?;
    assert_eq!(offered.commit.as_str(), commit('b'));
    assert_eq!(
        transport.requests().len(),
        before,
        "a check reads the saved catalog, never the pick's repository"
    );
    let statuses = source_statuses(&library.runtime)?;
    assert_eq!(statuses[0].offered_update(), Some(&offered));
    assert_eq!(
        statuses[0].source.pin.commit.as_str(),
        commit('a'),
        "nothing applied"
    );
    assert_eq!(sources_to_notify(&statuses, 2).len(), 1);
    let source_id = statuses[0].source.id.clone();
    record_update_check(
        &library.runtime,
        &source_id,
        UpdateCheckWrite::Notified { at_ms: 2 },
    )?;
    assert!(
        sources_to_notify(&source_statuses(&library.runtime)?, 3).is_empty(),
        "one notification per source per day"
    );

    assert_eq!(check(4)?, Ok(Some(offered.clone())));

    // Taken: the archive at the new pin is read and
    // resolved like any update.
    let status = source_statuses(&library.runtime)?
        .into_iter()
        .next()
        .ok_or("no source")?;
    let current = catalog.current();
    let read = read_update(
        &library.runtime,
        UpdateAccess {
            git: None,
            catalog: Some(&current),
            transport: Some(&transport),
        },
        &status,
        &offered,
        Caller::app(&AtomicBool::new(false)),
    )
    .map_err(|error| error.to_string())?;
    assert!(transport.requests().contains(&archive_at('b')));
    let members = resolutions(&read.plan, &[]);
    let mutation = resolve_update(&read, members).map_err(|error| error.to_string())?;
    let generation = library.runtime.coordinator().current_generation()?;
    let CommandResult::Mutation { .. } = library.runtime.execute(LibraryCommand::Mutate {
        generation,
        mutation,
    })?
    else {
        return Err("the update did not resolve".into());
    };
    let after = source_statuses(&library.runtime)?;
    assert_eq!(after[0].source.pin, offered);
    assert_eq!(after[0].offered_update(), None);
    let CommandResult::Resource { detail } = library.runtime.execute_direct(
        LibraryCommand::ReadResource {
            generation: library.runtime.coordinator().current_generation()?,
            resource_id: after[0].members[0].resource_id.clone(),
        },
        engine::operation::Actor::app(),
    )?
    else {
        return Err("no detail".into());
    };
    assert!(detail.resource.entrypoint_content.contains("better"));
    Ok(())
}

/// A Kitling pick updates automatically like any source (approvals plan, Open question 2):
/// once the catalog moves its pin and a check offers it, the daily pass applies it.
#[test]
fn a_pick_update_applies_automatically() -> TestResult {
    use crate::git::sources::Caller;
    use crate::sources::{
        UpdateAccess, UpdateOutcome, apply_offered_updates, check_source, source_statuses,
    };
    use std::sync::atomic::AtomicBool;

    let library = library()?;
    let transport = repository()?;
    let v1 = digest_of('a', NOTES_V1)?;
    let v2 = digest_of('b', NOTES_V2)?;
    let catalog = KitlingCatalog::open(config(
        signed(&catalog_json(1, Some(('a', &v1))), &PRIMARY_TEST_SEED)?,
        None,
    ));
    install(&library, &transport, &entry(&catalog)?)?;
    transport.serve(
        URL,
        signed(&catalog_json(2, Some(('b', &v2))), &PRIMARY_TEST_SEED)?,
    );
    assert_eq!(catalog.refresh(&transport)?, RefreshOutcome::Updated);
    let current = catalog.current();
    let access = UpdateAccess {
        git: None,
        catalog: Some(&current),
        transport: Some(&transport),
    };
    let cancel = AtomicBool::new(false);
    let status = source_statuses(&library.runtime)?
        .into_iter()
        .next()
        .ok_or("no source")?;
    let offered = check_source(&library.runtime, access, &status, 1, Caller::app(&cancel))?
        .map_err(|failure| failure.message)?
        .ok_or("the moved pin is offered")?;
    let outcomes =
        apply_offered_updates(&library.runtime, access, Caller::app(&cancel), |mutation| {
            let generation = library.runtime.coordinator().current_generation()?;
            library
                .runtime
                .execute(LibraryCommand::Mutate {
                    generation,
                    mutation,
                })
                .map(|_| ())
        })?;
    assert!(
        matches!(
            outcomes.as_slice(),
            [(id, UpdateOutcome::Applied { leaves_waiting: false, updated })]
                if *id == status.source.id && updated.len() == 1
        ),
        "{outcomes:?}"
    );
    let after = source_statuses(&library.runtime)?;
    assert_eq!(after[0].source.pin, offered);
    assert_eq!(after[0].offered_update(), None);
    Ok(())
}

/// A one-shot HTTP server on loopback: answers the first request with `response` and keeps the
/// raw request it received.
struct Server {
    port: u16,
    request: std::thread::JoinHandle<String>,
}

fn serve(response: String) -> Result<Server, std::io::Error> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    let request = std::thread::spawn(move || {
        let Ok((stream, _)) = listener.accept() else {
            return String::new();
        };
        let mut reader = BufReader::new(stream);
        let mut request = String::new();
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                break;
            }
            request.push_str(&line);
        }
        let _ = reader.get_mut().write_all(response.as_bytes());
        let _ = reader.get_mut().flush();
        request
    });
    Ok(Server { port, request })
}

fn http(status: &str, headers: &[(&str, String)], body: &str) -> String {
    let mut response = format!(
        "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n",
        body.len()
    );
    for (name, value) in headers {
        let _ = write!(response, "{name}: {value}\r\n");
    }
    response.push_str("\r\n");
    response.push_str(body);
    response
}

/// Over the real HTTP stack (a loopback server, plain HTTP so no certificate is needed; the rest
/// is the production transport): a request names Kitling and carries nothing credential-shaped.
#[test]
fn the_transport_sends_no_credentials() -> TestResult {
    let server = serve(http("200 OK", &[], "catalog"))?;
    let url = format!("http://127.0.0.1:{}/kitling-catalog.json", server.port);
    let mut body = String::new();
    HttpsTransport::for_loopback_tests()
        .open(&url, FetchLimits::CATALOG)?
        .read_to_string(&mut body)?;
    assert_eq!(body, "catalog");
    let request = server
        .request
        .join()
        .map_err(|_| "server thread")?
        .to_lowercase();
    assert!(request.contains("user-agent: kitling"), "{request}");
    for shape in ["authorization", "cookie", "token", "bearer"] {
        assert!(!request.contains(shape), "{shape} in {request}");
    }
    Ok(())
}

/// A redirect is never followed, to another host or anywhere: the `3xx` is a failure, and the
/// host it names gets no connection.
#[test]
fn the_transport_never_follows_a_redirect() -> TestResult {
    let elsewhere = TcpListener::bind("127.0.0.1:0")?;
    elsewhere.set_nonblocking(true)?;
    let target = format!("http://localhost:{}/steal", elsewhere.local_addr()?.port());
    let transport = HttpsTransport::for_loopback_tests();
    for (status, code) in [
        ("301 Moved Permanently", 301),
        ("302 Found", 302),
        ("307 Temporary Redirect", 307),
        ("308 Permanent Redirect", 308),
    ] {
        let server = serve(http(status, &[("location", target.clone())], ""))?;
        let url = format!("http://127.0.0.1:{}/kitling-catalog.json", server.port);
        let result = transport.open(&url, FetchLimits::CATALOG);
        server.request.join().map_err(|_| "server thread")?;
        assert_eq!(result.err(), Some(FetchError::Status(code)), "{status}");
        assert!(
            matches!(elsewhere.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock),
            "{status}: the redirect target was contacted"
        );
    }
    Ok(())
}

/// The production transport refuses anything but `https://` before connecting.
#[test]
fn the_production_transport_refuses_plain_http() {
    let refused =
        HttpsTransport::default().open("http://127.0.0.1:9/catalog", FetchLimits::CATALOG);
    assert!(matches!(refused, Err(FetchError::NotHttps)));
}
