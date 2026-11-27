//! Publishing into temp clones made with plain `git init` (Kitling itself never writes git), a
//! Library in a temp folder, and a temp `HOME` for the clones' git. Nothing reaches the network.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use domain::identifiers::ResourceId;
use domain::upstream::ProposedSource;
use engine::marketplace_follow::FollowedMarketplace;
use engine::mutations::LibraryMutation;
use engine::publication::{PublicationLayout, PublicationState};
use harnesses::{configuration::HarnessConfiguration, inventory::HarnessEnvironment};
use storage::library_location::resolve_library_location;
use tempfile::TempDir;

use super::*;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const SKILL: &str = "---\nname: ui-ux-review\ndescription: Reviews a screen.\n---\n# Review\n";

/// Whether a `git` is on `PATH`; a test that needs one skips with a message otherwise.
fn has_git(test: &str) -> bool {
    let found = Command::new("git").arg("--version").output().is_ok();
    if !found {
        eprintln!("skipped {test}: git is not installed");
    }
    found
}

/// Runs `git` in `folder` with no user or system configuration and `home` as `HOME`.
fn git(home: &Path, folder: &Path, args: &[&str]) -> TestResult {
    let output = Command::new("git")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
        .env("GIT_COMMITTER_NAME", "Fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
        .current_dir(folder)
        .args(args)
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    Ok(())
}

/// A temp Library holding the Skill `ui-ux-review`, opened as a runtime.
struct Fixture {
    temp: TempDir,
    runtime: LibraryRuntime,
    skill: ResourceId,
    /// The Skill as created.
    created: domain::resource::Resource,
}

impl Fixture {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        for folder in ["home", "library"] {
            fs::create_dir_all(temp.path().join(folder))?;
        }
        let resource = storage::authoring::ResourceAuthoring::default().create_resource(
            &temp.path().join("library"),
            storage::test_support::skill_input("ui-ux-review", SKILL),
        )?;
        let runtime = LibraryRuntime::open(
            resolve_library_location(&temp.path().join("library"))?,
            HarnessConfiguration::default(),
            HarnessEnvironment::for_home(temp.path().join("home")),
        )?;
        Ok(Self {
            skill: ResourceId::try_new(resource.id.to_string())?,
            created: resource,
            temp,
            runtime,
        })
    }

    fn home(&self) -> PathBuf {
        self.temp.path().join("home")
    }

    /// A clone at `name` made with `git init`, its `origin` at `url` when given.
    fn clone(&self, name: &str, url: Option<&str>) -> Result<PathBuf, Box<dyn std::error::Error>> {
        let clone = self.temp.path().join(name);
        fs::create_dir_all(&clone)?;
        git(
            &self.home(),
            &clone,
            &["init", "--quiet", "--initial-branch=main"],
        )?;
        git(&self.home(), &clone, &["config", "user.name", "Fixture"])?;
        if let Some(url) = url {
            git(&self.home(), &clone, &["remote", "add", "origin", url])?;
        }
        Ok(clone)
    }

    fn commit_all(&self, clone: &Path) -> TestResult {
        git(&self.home(), clone, &["add", "-A"])?;
        git(&self.home(), clone, &["commit", "--quiet", "-m", "publish"])
    }

    fn states(&self) -> Result<Vec<PublicationState>, Box<dyn std::error::Error>> {
        Ok(state(&self.runtime, &self.skill)?
            .into_iter()
            .map(|status| status.state)
            .collect())
    }

    /// Saves a second version of the Skill through the Library.
    fn edit_skill(&self, content: &str) -> TestResult {
        let library = self.temp.path().join("library");
        let resource = &self.created;
        let precondition = storage::test_support::test_store_precondition(&library, resource)?;
        let generation = self.runtime.coordinator().current_generation()?;
        self.runtime.execute_direct(
            LibraryCommand::Mutate {
                generation,
                mutation: LibraryMutation::UpdateResource {
                    input: domain::inputs::UpdateResourceInput {
                        id: self.skill.clone(),
                        name: resource.name.clone(),
                        description: resource.description.clone(),
                        content: content.to_owned(),
                        tags: Vec::new(),
                        invocation_policy: resource.invocation_policy,
                    },
                    precondition,
                },
            },
            Actor::app(),
        )?;
        Ok(())
    }
}

/// Make it a marketplace, then each state as the folder, the Skill and git change: waiting to
/// commit, published, behind (Update it there), changed outside Kitling (refused unless the
/// user replaces it), and missing. Forgetting the row leaves the clone alone.
#[test]
#[expect(clippy::too_many_lines, reason = "each state in turn, on one clone")]
fn a_publication_follows_the_folder_the_skill_and_git() -> TestResult {
    if !has_git("a_publication_follows_the_folder_the_skill_and_git") {
        return Ok(());
    }
    let fixture = Fixture::new()?;
    let clone = fixture.clone(
        "team-plugins",
        Some("https://github.com/acme/team-plugins.git"),
    )?;
    let created = create(&fixture.runtime, &fixture.skill, &clone)?;
    assert_eq!(
        (
            created.publication.skill_path.as_str(),
            created.publication.layout,
            created.publication.created_by_kitling,
            created.publication.remote_identity.as_deref(),
        ),
        (
            "skills/ui-ux-review",
            PublicationLayout::Bundle,
            true,
            Some("github.com/acme/team-plugins")
        )
    );
    assert!(
        created
            .written
            .contains(&clone.join("skills/ui-ux-review/SKILL.md"))
    );
    assert_eq!(
        fs::read_to_string(clone.join("skills/ui-ux-review/SKILL.md"))?,
        SKILL
    );
    assert_eq!(fixture.states()?, [PublicationState::WaitingToCommit]);
    fixture.commit_all(&clone)?;
    assert_eq!(fixture.states()?, [PublicationState::Published]);

    fixture.edit_skill(&SKILL.replace("# Review", "# Review, better"))?;
    assert_eq!(fixture.states()?, [PublicationState::Behind]);
    let candidate = Destination::Candidate(clone.clone());
    let updated = publish(
        &fixture.runtime,
        &fixture.skill,
        &candidate,
        OnChangedThere::Refuse,
        &[],
    )?;
    assert!(
        updated.publication.created_by_kitling,
        "a marketplace Kitling made stays its own"
    );
    assert_eq!(
        publications(&fixture.runtime)?
            .into_iter()
            .map(|publication| publication.revision_id)
            .collect::<Vec<_>>(),
        std::slice::from_ref(&updated.publication.revision_id),
        "one row per clone, at the version published"
    );
    assert_ne!(
        updated.publication.revision_id,
        created.publication.revision_id
    );
    assert_eq!(fixture.states()?, [PublicationState::WaitingToCommit]);
    fixture.commit_all(&clone)?;

    fs::write(
        clone.join("skills/ui-ux-review/NOTES.md"),
        "a teammate's note\n",
    )?;
    assert_eq!(fixture.states()?, [PublicationState::ChangedThere]);
    let refused = publish(
        &fixture.runtime,
        &fixture.skill,
        &candidate,
        OnChangedThere::Refuse,
        &[],
    );
    assert!(
        matches!(refused, Err(PublishFailure::ChangedThere(_))),
        "{refused:?}"
    );
    assert!(
        clone.join("skills/ui-ux-review/NOTES.md").exists(),
        "nothing was written"
    );
    publish(
        &fixture.runtime,
        &fixture.skill,
        &candidate,
        OnChangedThere::Replace,
        &[],
    )?;
    assert!(!clone.join("skills/ui-ux-review/NOTES.md").exists());
    assert_eq!(
        fixture.states()?,
        [PublicationState::Published],
        "the folder is back to what was committed"
    );

    fs::remove_dir_all(clone.join("skills/ui-ux-review"))?;
    assert_eq!(fixture.states()?, [PublicationState::Missing]);
    forget(&fixture.runtime, &fixture.skill, &clone)?;
    assert!(fixture.states()?.is_empty());
    assert!(clone.join(".claude-plugin/marketplace.json").is_file());
    Ok(())
}

/// The sheet offers clones with a publication first, then Projects with a catalog, then
/// Projects whose `origin` is a followed marketplace, each folder once; a gone folder and a
/// Project that is none of these are left out.
#[test]
fn candidates_come_from_publications_projects_and_follows() -> TestResult {
    if !has_git("candidates_come_from_publications_projects_and_follows") {
        return Ok(());
    }
    let fixture = Fixture::new()?;
    let published = fixture.clone("published", None)?;
    let gone = fixture.temp.path().join("gone");
    fs::create_dir_all(&gone)?;
    let with_catalog = fixture.temp.path().join("with-catalog");
    fs::create_dir_all(with_catalog.join(".cursor-plugin"))?;
    fs::write(
        with_catalog.join(".cursor-plugin/marketplace.json"),
        r#"{"name": "with-catalog", "plugins": [{"name": "with-catalog", "source": "./"}]}"#,
    )?;
    let followed_clone = fixture.clone("followed", Some("git@github.com:acme/team-plugins.git"))?;
    let plain = fixture.clone("plain", Some("https://github.com/acme/app"))?;
    let publication = |clone: &Path, at_ms| -> Result<Publication, Box<dyn std::error::Error>> {
        Ok(Publication {
            resource_id: fixture.skill.clone(),
            clone_path: clone.to_path_buf(),
            remote_identity: None,
            skill_path: "skills/ui-ux-review".into(),
            layout: PublicationLayout::Bundle,
            created_by_kitling: false,
            revision_id: domain::identifiers::RevisionId::try_new("revision-1")?,
            files_digest: domain::identifiers::BundleDigest::try_new(format!(
                "sha256:{}",
                "a".repeat(64)
            ))?,
            published_at_ms: at_ms,
        })
    };
    let publications = [publication(&published, 2)?, publication(&gone, 1)?];
    fs::remove_dir_all(&gone)?;
    let followed = [FollowedMarketplace {
        catalog: ProposedSource::parse("https://github.com/acme/team-plugins", None, None)?,
        followed_at_ms: 1,
        catalog_commit: None,
        catalog_plugins: std::collections::BTreeSet::new(),
        seen_plugins: None,
        checked_at_ms: None,
        notified_at_ms: None,
    }];
    let projects = [plain, followed_clone, with_catalog, published];
    let found = candidates_from(&publications, &projects, &followed);
    assert_eq!(
        found
            .iter()
            .map(|candidate| (candidate.name.as_str(), candidate.reason))
            .collect::<Vec<_>>(),
        [
            ("published", CandidateReason::Published),
            ("with-catalog", CandidateReason::HasCatalog),
            ("followed", CandidateReason::FollowsMarketplace),
        ]
    );
    assert_eq!(
        found
            .iter()
            .map(|candidate| candidate.status.clone())
            .collect::<Vec<_>>(),
        [
            CandidateStatus::NotAMarketplaceYet,
            CandidateStatus::Marketplace,
            CandidateStatus::NotAMarketplaceYet,
        ],
        "an empty clone can be made a marketplace"
    );
    Ok(())
}

/// A destination must still be a candidate unless the user chose it; a repository with other
/// code is never made a marketplace; and the folder picker's Share routes through publish.
#[test]
fn a_destination_is_a_candidate_or_chosen_and_never_other_code() -> TestResult {
    if !has_git("a_destination_is_a_candidate_or_chosen_and_never_other_code") {
        return Ok(());
    }
    let fixture = Fixture::new()?;
    let elsewhere = fixture.clone("elsewhere", None)?;
    let refused = publish(
        &fixture.runtime,
        &fixture.skill,
        &Destination::Candidate(elsewhere.clone()),
        OnChangedThere::Refuse,
        &[],
    );
    assert!(
        matches!(&refused, Err(PublishFailure::NotACandidate(path)) if path == &elsewhere),
        "{refused:?}"
    );
    let no_catalog = publish(
        &fixture.runtime,
        &fixture.skill,
        &Destination::Chosen(elsewhere.clone()),
        OnChangedThere::Refuse,
        &[],
    );
    assert!(
        matches!(
            no_catalog,
            Err(PublishFailure::Publish(PublishError::NotAMarketplace))
        ),
        "{no_catalog:?}"
    );

    let app = fixture.clone("app", None)?;
    fs::write(app.join("main.rs"), "fn main() {}\n")?;
    let other_code = create(&fixture.runtime, &fixture.skill, &app);
    assert!(
        matches!(other_code, Err(PublishFailure::HasOtherCode)),
        "{other_code:?}"
    );
    assert!(!app.join(".claude-plugin").exists(), "nothing was written");
    assert!(publications(&fixture.runtime)?.is_empty());

    let written = share_to_folder(&fixture.runtime, &fixture.skill, &elsewhere)?;
    assert!(written.contains(&elsewhere.join("skills/ui-ux-review/SKILL.md")));
    assert_eq!(fixture.states()?, [PublicationState::WaitingToCommit]);
    let again = share_to_folder(&fixture.runtime, &fixture.skill, &elsewhere)?;
    assert!(
        again.is_empty(),
        "sharing the same version again writes nothing"
    );
    Ok(())
}

/// The sheet's "N files to add" and the changed-there dialog's "N files differ" come from the
/// same plan the publish makes, before anything is written: a folder that isn't a marketplace
/// yet lists the bundle and the Skill; a changed folder lists only what Replace changes.
#[test]
fn a_preview_lists_what_a_publish_would_write_and_writes_nothing() -> TestResult {
    if !has_git("a_preview_lists_what_a_publish_would_write_and_writes_nothing") {
        return Ok(());
    }
    let fixture = Fixture::new()?;
    let clone = fixture.clone("team-plugins", None)?;
    assert_eq!(status_of(&clone), CandidateStatus::NotAMarketplaceYet);
    assert!(matches!(
        status_of(Path::new("relative")),
        CandidateStatus::Unsupported(_)
    ));
    let before = preview(
        &fixture.runtime,
        &fixture.skill,
        &clone,
        OnChangedThere::Refuse,
    )?;
    assert_eq!(
        before,
        [
            ".agents/plugins/marketplace.json",
            ".claude-plugin/marketplace.json",
            ".claude-plugin/plugin.json",
            ".codex-plugin/plugin.json",
            ".cursor-plugin/marketplace.json",
            ".cursor-plugin/plugin.json",
            "package.json",
            "skills/ui-ux-review/SKILL.md",
        ]
        .map(PathBuf::from)
    );
    assert!(
        !clone.join(".claude-plugin").exists(),
        "a preview writes nothing"
    );

    create(&fixture.runtime, &fixture.skill, &clone)?;
    assert_eq!(status_of(&clone), CandidateStatus::Marketplace);
    assert!(
        preview(
            &fixture.runtime,
            &fixture.skill,
            &clone,
            OnChangedThere::Refuse
        )?
        .is_empty(),
        "the marketplace already holds this version"
    );
    fs::write(clone.join("skills/ui-ux-review/NOTES.md"), "a note\n")?;
    let refused = preview(
        &fixture.runtime,
        &fixture.skill,
        &clone,
        OnChangedThere::Refuse,
    );
    assert!(
        matches!(refused, Err(PublishFailure::ChangedThere(_))),
        "{refused:?}"
    );
    let differs = preview(
        &fixture.runtime,
        &fixture.skill,
        &clone,
        OnChangedThere::Replace,
    )?;
    assert!(
        differs.contains(&PathBuf::from("skills/ui-ux-review/NOTES.md")),
        "{differs:?}"
    );
    assert!(clone.join("skills/ui-ux-review/NOTES.md").exists());
    Ok(())
}

/// Export a copy saves the Skill's folder as one zip named for the Skill's folder, with each
/// file's bytes and executable bit, and leaves no partial file behind.
#[test]
fn export_a_copy_saves_the_skill_folder_as_one_zip() -> TestResult {
    use std::io::Read as _;
    let fixture = Fixture::new()?;
    let destination = fixture.temp.path().join("ui-ux-review.zip");
    export_copy(&fixture.runtime, &fixture.skill, &destination)?;
    let mut archive = zip::ZipArchive::new(fs::File::open(&destination)?)?;
    let mut entries = Vec::new();
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        let mut content = String::new();
        entry.read_to_string(&mut content)?;
        entries.push((
            entry.name()?.into_owned(),
            entry.unix_mode().map(|mode| mode & 0o777),
            content,
        ));
    }
    assert_eq!(
        entries,
        [(
            "ui-ux-review/SKILL.md".to_owned(),
            Some(0o644),
            SKILL.to_owned()
        )]
    );
    let leftovers = fs::read_dir(fixture.temp.path())?
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
        .count();
    assert_eq!(leftovers, 0);

    let missing = fixture.temp.path().join("gone/ui-ux-review.zip");
    let failed = export_copy(&fixture.runtime, &fixture.skill, &missing);
    assert!(
        matches!(failed, Err(PublishFailure::Library(_))),
        "{failed:?}"
    );
    Ok(())
}

/// A copy Export a copy saved opens as the same skill: the zip unpacks (`opened_archives`) into a
/// folder whose bundle, evals included, has the Skill's own digest.
#[test]
fn an_exported_copy_opens_with_the_same_bundle_digest() -> TestResult {
    let fixture = Fixture::new()?;
    let (_, head_revision, _) = head(&fixture.runtime, &fixture.skill)?;
    storage::authoring::ResourceAuthoring::default().save_eval_suite(
        &fixture.temp.path().join("library"),
        &fixture.skill,
        &[(
            "evals/evals.json".to_owned(),
            br#"{"skill_name":"ui-ux-review","evals":[]}"#.to_vec(),
        )],
        &head_revision,
        domain::revision::RevisionOrigin::EditedInKitling,
    )?;
    let (skill, _, files) = head(&fixture.runtime, &fixture.skill)?;
    assert!(
        files
            .iter()
            .any(|file| file.relative_path == "evals/evals.json"),
        "the eval suite was not saved"
    );
    let destination = fixture.temp.path().join("ui-ux-review.zip");
    export_copy(&fixture.runtime, &fixture.skill, &destination)?;
    let opened = crate::opened_archives::open_archive(
        &crate::opened_archives::archives_directory(&fixture.temp.path().join("support")),
        &destination,
    )?;
    let bundle = harnesses::folder_import::read_folder(opened.folder())?;
    assert_eq!(bundle.digest, skill.bundle_digest);
    assert_eq!(
        bundle
            .files
            .iter()
            .map(|file| file.manifest.relative_path.as_str())
            .collect::<Vec<_>>(),
        ["SKILL.md", "evals/evals.json"]
    );
    Ok(())
}
