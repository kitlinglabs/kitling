//! A copy Kitling delivered or adopted that someone edited in its harness. An edit to a copy
//! that held the head is adopted as the new head on the next observation and reaches every
//! other Target; any other edit is listed as the user's own copy, for them to choose Use the
//! copy's version, Use Kitling's version, or Keep theirs.

use super::*;
use domain::installation::{InstallationReceipt, InstallationStatus};
use domain::revision::RevisionOrigin;
use engine::read_models::{LibraryStatusReadModel, ResourceDetail, TakenCopyReason};
use std::error::Error;
use std::path::PathBuf;
use storage::test_support::revision_origins;

const LIBRARY_SKILL: &str =
    "---\nname: code-review\ndescription: Library review\n---\n\n# Library review\n";
const EDITED_SKILL: &str =
    "---\nname: code-review\ndescription: Library review\n---\n\n# Library review, edited\n";
const USER_SKILL: &str =
    "---\nname: code-review\ndescription: Library review\n---\n\n# My own review\n";

/// A Library `code-review` Skill, created in Kitling (which the model may run, so every harness
/// receives its files verbatim) or adopted from a person's copy ([`Self::adopted`]), delivered
/// automatically to every harness the home has.
struct Delivered {
    library: tempfile::TempDir,
    home: tempfile::TempDir,
    coordinator: LibraryCoordinator<SqliteLibraryBackend>,
}

impl Delivered {
    fn new() -> Result<Self, Box<dyn Error>> {
        let library = tempdir()?;
        let home = tempdir()?;
        for root in [".claude", ".codex", ".cursor", ".agents"] {
            fs::create_dir_all(home.path().join(root).join("skills"))?;
        }
        ResourceAuthoring::default().create_resource(
            library.path(),
            CreateResourceInput {
                description: "Library review".to_owned(),
                invocation_policy: domain::resource::InvocationPolicy {
                    allow_model_invocation: true,
                    ..domain::resource::InvocationPolicy::default()
                },
                ..skill_input("code-review", LIBRARY_SKILL)
            },
        )?;
        let coordinator = LibraryCoordinator::new(
            LibraryId::from_u128(1),
            SqliteLibraryBackend::new(library.path(), HarnessEnvironment::for_home(home.path())),
            CoordinatorConfig::default(),
        );
        let fixture = Self {
            library,
            home,
            coordinator,
        };
        fixture.observe()?;
        assert!(fixture.deliver()? > 1, "delivered to several harnesses");
        assert!(
            fixture
                .receipts()?
                .iter()
                .all(|receipt| receipt.status == InstallationStatus::InSync)
        );
        Ok(fixture)
    }

    /// The Skill adopted from the person's copy at `copy` (relative to the home) holding
    /// `content`, then delivered automatically to every other harness.
    fn adopted(copy: &str, content: &str) -> Result<Self, Box<dyn Error>> {
        let library = tempdir()?;
        let home = tempdir()?;
        for root in [".claude", ".codex", ".cursor", ".agents", ".pi/agent"] {
            fs::create_dir_all(home.path().join(root).join("skills"))?;
        }
        let copy = home.path().join(copy);
        fs::create_dir_all(&copy)?;
        fs::write(copy.join("SKILL.md"), content)?;
        let coordinator = LibraryCoordinator::new(
            LibraryId::from_u128(1),
            SqliteLibraryBackend::new(library.path(), HarnessEnvironment::for_home(home.path())),
            CoordinatorConfig::default(),
        );
        let fixture = Self {
            library,
            home,
            coordinator,
        };
        let CommandResult::SourceRefresh { result, .. } =
            fixture
                .coordinator
                .execute(LibraryCommand::ObserveSources {
                    generation: fixture.coordinator.current_generation()?,
                    request: SourceRefreshRequest::full_scan(),
                })?
        else {
            return Err("source observation did not complete".into());
        };
        fixture.mutate(LibraryMutation::AdoptNativeResources {
            candidates: result
                .candidates
                .into_iter()
                .map(|candidate| candidate.candidate)
                .collect(),
        })?;
        fixture.deliver()?;
        fixture.observe()?;
        assert_eq!(fixture.library_text()?, content);
        assert!(fixture.detail()?.taken_copies.is_empty());
        Ok(fixture)
    }

    /// Observes every harness, as the desktop's full refresh does.
    fn observe(&self) -> Result<LibraryStatusReadModel, Box<dyn Error>> {
        let CommandResult::SourceRefresh { read_model, .. } =
            self.coordinator.execute(LibraryCommand::ObserveSources {
                generation: self.coordinator.current_generation()?,
                request: SourceRefreshRequest::full_scan(),
            })?
        else {
            return Err("source observation did not complete".into());
        };
        Ok(read_model)
    }

    /// Plans every Target automatic reconciliation would reach (eligible, and no copy there
    /// waiting for the user) and applies each plan it would apply; how many it applied.
    fn deliver(&self) -> Result<usize, Box<dyn Error>> {
        let resource = self.resource()?;
        let detail = self.detail()?;
        let mut applied = 0;
        for target in detail.targets.iter().filter(|target| {
            engine::target_application::automatic_target_is_eligible(&detail, target)
                && !detail.installation_receipts.iter().any(|receipt| {
                    receipt.target_id == target.id && receipt.status == InstallationStatus::Modified
                })
        }) {
            let planned = self
                .coordinator
                .execute(LibraryCommand::PrepareInstallPlan {
                    generation: self.coordinator.current_generation()?,
                    resource_id: resource.id.clone(),
                    target_id: target.id.to_string(),
                    expected_target_root: target
                        .install_root(resource.kind)
                        .to_string_lossy()
                        .into_owned(),
                    precondition: current_precondition(&self.coordinator, &resource.id)?,
                    targets: None,
                });
            let Ok(CommandResult::TargetInstallPlan { plan, .. }) = planned else {
                continue;
            };
            if !plan.needs_automatic_delivery(&self.resource()?) {
                continue;
            }
            self.mutate(LibraryMutation::Install {
                plan: Box::new(plan.into_plan()),
            })?;
            applied += 1;
        }
        Ok(applied)
    }

    fn mutate(&self, mutation: LibraryMutation) -> Result<(), Box<dyn Error>> {
        self.coordinator.execute(LibraryCommand::Mutate {
            generation: self.coordinator.current_generation()?,
            mutation,
        })?;
        Ok(())
    }

    fn resource(&self) -> Result<domain::resource::Resource, Box<dyn Error>> {
        let snapshot = load_test_snapshot(self.library.path())?;
        assert_eq!(
            snapshot.resources.len(),
            1,
            "no copy became a Resource of its own"
        );
        Ok(snapshot.resources[0].clone())
    }

    /// The detail as the Resource page reads it, taken copies included.
    fn detail(&self) -> Result<ResourceDetail, Box<dyn Error>> {
        let CommandResult::Resource { detail, .. } =
            self.coordinator
                .execute(LibraryCommand::ReadResourceReview {
                    generation: self.coordinator.current_generation()?,
                    resource_id: self.resource()?.id.clone(),
                })?
        else {
            return Err("Resource detail read did not complete".into());
        };
        Ok(*detail)
    }

    fn library_text(&self) -> Result<String, Box<dyn Error>> {
        let resource = self.resource()?;
        let files = load_resource_files(self.library.path(), &resource)?;
        let entrypoint = files
            .files()
            .iter()
            .find(|file| file.relative_path == "SKILL.md")
            .ok_or("Library entrypoint missing")?;
        Ok(String::from_utf8(entrypoint.content.clone())?)
    }

    fn receipts(&self) -> Result<Vec<InstallationReceipt>, Box<dyn Error>> {
        Ok(load_test_snapshot(self.library.path())?.installation_receipts)
    }

    fn receipt(&self, harness: HarnessId) -> Result<Option<InstallationReceipt>, Box<dyn Error>> {
        Ok(self
            .receipts()?
            .into_iter()
            .find(|receipt| receipt.harness == harness && receipt.scope == Scope::User))
    }

    /// Cursor's copy of the skill, which the tests edit as a person would.
    fn cursor_copy(&self) -> PathBuf {
        self.home.path().join(".cursor/skills/code-review")
    }

    fn cursor_target(&self) -> Result<String, Box<dyn Error>> {
        Ok(self
            .receipt(HarnessId::Cursor)?
            .ok_or("no Cursor receipt")?
            .target_id
            .to_string())
    }

    fn copy_text(&self, harness: HarnessId) -> Result<String, Box<dyn Error>> {
        let receipt = self.receipt(harness)?.ok_or("no receipt")?;
        Ok(fs::read_to_string(
            Path::new(&receipt.artifact_root).join("SKILL.md"),
        )?)
    }

    /// Saves `content` as the Library's next version, as the editor does.
    fn edit_library(&self, content: &str) -> Result<(), Box<dyn Error>> {
        let resource = self.resource()?;
        self.mutate(LibraryMutation::UpdateResource {
            input: UpdateResourceInput {
                id: resource.id.clone(),
                name: resource.name.clone(),
                description: resource.description.clone(),
                content: content.to_owned(),
                tags: resource.tags.clone(),
                invocation_policy: resource.invocation_policy,
            },
            precondition: current_precondition(&self.coordinator, &resource.id)?,
        })
    }

    /// The Library edited first, then Cursor's copy edited with the user's own text before
    /// delivery reached it; observed, so the copy waits for the user.
    fn both_edited() -> Result<Self, Box<dyn Error>> {
        let fixture = Self::new()?;
        fixture.edit_library(EDITED_SKILL)?;
        fs::write(fixture.cursor_copy().join("SKILL.md"), USER_SKILL)?;
        fixture.observe()?;
        assert_eq!(
            fixture
                .receipt(HarnessId::Cursor)?
                .map(|receipt| receipt.status),
            Some(InstallationStatus::Modified)
        );
        Ok(fixture)
    }

    /// Asserts the edited Cursor copy is listed as the user's own and nothing was adopted.
    fn assert_waits_for_the_user(&self, library_text: &str) -> Result<(), Box<dyn Error>> {
        assert_eq!(self.library_text()?, library_text, "nothing was adopted");
        assert_eq!(
            self.receipt(HarnessId::Cursor)?
                .map(|receipt| receipt.status),
            Some(InstallationStatus::Modified)
        );
        let detail = self.detail()?;
        let [copy] = detail.taken_copies.as_slice() else {
            return Err(format!("one taken copy: {:?}", detail.taken_copies).into());
        };
        assert_eq!(copy.reason, TakenCopyReason::OwnEdits);
        assert!(
            same_path(Path::new(&copy.path), &self.cursor_copy()),
            "{copy:?}"
        );
        assert_eq!(copy.target_ids, [self.cursor_target()?]);
        Ok(())
    }

    /// The person's copy at `copy` (relative to the home).
    fn home_copy(&self, copy: &str) -> PathBuf {
        self.home.path().join(copy)
    }

    /// Asserts every source at `copy` tracks the head as Kitling's: its baseline and the bytes
    /// last read there are the head.
    fn assert_sources_hold_the_head(&self, copy: &str) -> Result<(), Box<dyn Error>> {
        let resource = self.resource()?;
        let sources = resource
            .sources
            .iter()
            .filter(|source| same_path(Path::new(&source.real_path), &self.home_copy(copy)))
            .collect::<Vec<_>>();
        assert!(!sources.is_empty(), "the copy is tracked: {sources:?}");
        for source in sources {
            assert_eq!(source.adopted_digest, resource.bundle_digest.as_str());
            assert_eq!(
                source.observed_digest.as_deref(),
                Some(resource.bundle_digest.as_str())
            );
        }
        Ok(())
    }

    /// Forgets the bytes last read at every source, as a Library from before they were
    /// recorded holds them.
    fn forget_observed_digests(&self) -> Result<(), Box<dyn Error>> {
        let mut snapshot = load_test_snapshot(self.library.path())?;
        for resource in &mut snapshot.resources {
            let sources = resource
                .sources
                .iter()
                .cloned()
                .map(|source| NativeSourceRef {
                    observed_digest: None,
                    ..source
                })
                .collect();
            resource.replace_sources(sources)?;
        }
        LibraryStore::open(self.library.path())?
            .publish_authoritative_snapshot(&snapshot, "legacy-observed-digests")?;
        Ok(())
    }
}

fn same_path(left: &Path, right: &Path) -> bool {
    left.canonicalize().ok() == right.canonicalize().ok()
}

/// An edit to a delivered copy that held the head verbatim becomes the head on the next
/// observation, adopted from that copy; its receipt reads in sync, and automatic delivery takes
/// the edit to every other harness, after which nothing needs attention.
#[test]
fn an_edit_to_a_copy_holding_the_head_is_adopted_and_delivered() -> Result<(), Box<dyn Error>> {
    let fixture = Delivered::new()?;
    fs::write(fixture.cursor_copy().join("SKILL.md"), EDITED_SKILL)?;
    fixture.observe()?;

    assert_eq!(fixture.library_text()?, EDITED_SKILL);
    let resource = fixture.resource()?;
    let origins = revision_origins(fixture.library.path(), resource.id.as_str())?;
    assert_eq!(
        origins.len(),
        2,
        "the old head stays in the history: {origins:?}"
    );
    assert_eq!(
        origins[0],
        Some(RevisionOrigin::AdoptedFromSource {
            path: "~/.cursor/skills/code-review".to_owned()
        })
    );
    assert_eq!(
        fixture
            .receipt(HarnessId::Cursor)?
            .map(|receipt| receipt.status),
        Some(InstallationStatus::InSync)
    );
    assert!(
        fixture
            .receipts()?
            .iter()
            .all(|receipt| receipt.status != InstallationStatus::Modified)
    );
    assert!(fixture.detail()?.taken_copies.is_empty());

    assert!(fixture.deliver()? > 0);
    assert_eq!(fixture.copy_text(HarnessId::Codex)?, EDITED_SKILL);
    assert_eq!(fixture.copy_text(HarnessId::Cursor)?, EDITED_SKILL);
    assert_eq!(fixture.observe()?.attention_count, 0);
    Ok(())
}

/// The Library moved on before the copy was edited: both sides changed, so the copy is listed
/// as the user's own and nothing is adopted.
#[test]
fn an_edit_to_an_outdated_copy_waits_for_the_user() -> Result<(), Box<dyn Error>> {
    let fixture = Delivered::both_edited()?;
    fixture.assert_waits_for_the_user(EDITED_SKILL)?;
    fixture.deliver()?;
    assert_eq!(
        fixture.copy_text(HarnessId::Cursor)?,
        USER_SKILL,
        "never written over"
    );
    assert_eq!(fixture.copy_text(HarnessId::Codex)?, EDITED_SKILL);
    Ok(())
}

/// An edit adding an executable script raises a permission question, so it is never adopted
/// on its own.
#[cfg(unix)]
#[test]
fn an_edit_adding_an_executable_script_waits_for_the_user() -> Result<(), Box<dyn Error>> {
    use std::os::unix::fs::PermissionsExt as _;

    let fixture = Delivered::new()?;
    let script = fixture.cursor_copy().join("scripts/review.sh");
    fs::create_dir_all(script.parent().ok_or("no scripts folder")?)?;
    fs::write(&script, "#!/bin/sh\necho review\n")?;
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755))?;
    fixture.observe()?;
    fixture.assert_waits_for_the_user(LIBRARY_SKILL)
}

/// An edit adding a capability field (`allowed-tools`) raises a permission question, so it is
/// never adopted on its own.
#[test]
fn an_edit_adding_a_capability_field_waits_for_the_user() -> Result<(), Box<dyn Error>> {
    let fixture = Delivered::new()?;
    fs::write(
        fixture.cursor_copy().join("SKILL.md"),
        "---\nname: code-review\ndescription: Library review\nallowed-tools: Bash\n---\n\n# Library review\n",
    )?;
    fixture.observe()?;
    fixture.assert_waits_for_the_user(LIBRARY_SKILL)
}

/// Use the copy's version: the copy becomes the head, the previous head stays in the history,
/// the copy's receipt reads in sync, and once delivered nothing needs attention.
#[test]
fn using_the_copys_version_makes_it_the_head() -> Result<(), Box<dyn Error>> {
    let fixture = Delivered::both_edited()?;
    let resource_id = fixture.resource()?.id.clone();
    fixture.mutate(LibraryMutation::UseCopyVersion {
        resource_id: resource_id.clone(),
        target_ids: fixture.detail()?.taken_copies[0].target_ids.clone(),
    })?;

    assert_eq!(fixture.library_text()?, USER_SKILL);
    assert!(
        LibraryStore::open(fixture.library.path())?.revision_holds_file(
            &resource_id,
            &harnesses::fingerprint::sha256(EDITED_SKILL.as_bytes()),
        )?,
        "the previous head stays in the history"
    );
    assert_eq!(
        revision_origins(fixture.library.path(), resource_id.as_str())?[0],
        Some(RevisionOrigin::AdoptedFromSource {
            path: "~/.cursor/skills/code-review".to_owned()
        })
    );
    assert_eq!(
        fixture
            .receipt(HarnessId::Cursor)?
            .map(|receipt| receipt.status),
        Some(InstallationStatus::InSync)
    );
    assert_eq!(fixture.copy_text(HarnessId::Cursor)?, USER_SKILL);
    assert!(fixture.detail()?.taken_copies.is_empty());

    fixture.deliver()?;
    assert_eq!(fixture.copy_text(HarnessId::Codex)?, USER_SKILL);
    assert_eq!(fixture.observe()?.attention_count, 0);
    Ok(())
}

/// Use Kitling's version: the copy is kept as a version, the head stays, and the head is
/// written over the copy, whose receipt then reads in sync.
#[test]
fn using_kitlings_version_keeps_the_edited_copy_and_writes_over_it() -> Result<(), Box<dyn Error>> {
    let fixture = Delivered::both_edited()?;
    let resource_id = fixture.resource()?.id.clone();
    fixture.mutate(LibraryMutation::TakeOverCopies {
        resource_id: resource_id.clone(),
        target_ids: fixture.detail()?.taken_copies[0].target_ids.clone(),
    })?;

    assert_eq!(fixture.library_text()?, EDITED_SKILL, "the head stays");
    assert!(
        LibraryStore::open(fixture.library.path())?.revision_holds_file(
            &resource_id,
            &harnesses::fingerprint::sha256(USER_SKILL.as_bytes()),
        )?,
        "the copy is kept as a version"
    );
    assert_eq!(fixture.copy_text(HarnessId::Cursor)?, EDITED_SKILL);
    assert_eq!(
        fixture
            .receipt(HarnessId::Cursor)?
            .map(|receipt| receipt.status),
        Some(InstallationStatus::InSync)
    );
    assert!(fixture.detail()?.taken_copies.is_empty());
    Ok(())
}

/// Keep theirs: the copy's receipt is forgotten and its files stay; nothing needs attention, and
/// automatic delivery never writes there again.
#[test]
fn keeping_theirs_forgets_the_edited_copys_receipt() -> Result<(), Box<dyn Error>> {
    let fixture = Delivered::both_edited()?;
    let resource_id = fixture.resource()?.id.clone();
    fixture.mutate(LibraryMutation::ExcludeTarget {
        resource_id,
        target_id: fixture.cursor_target()?,
    })?;

    assert_eq!(fixture.receipt(HarnessId::Cursor)?, None);
    assert_eq!(
        fs::read_to_string(fixture.cursor_copy().join("SKILL.md"))?,
        USER_SKILL
    );
    assert!(fixture.detail()?.taken_copies.is_empty());
    fixture.deliver()?;
    assert_eq!(fixture.observe()?.attention_count, 0);
    fixture.edit_library(LIBRARY_SKILL)?;
    fixture.deliver()?;
    assert_eq!(
        fs::read_to_string(fixture.cursor_copy().join("SKILL.md"))?,
        USER_SKILL,
        "never written there again"
    );
    assert_eq!(fixture.receipt(HarnessId::Cursor)?, None);
    Ok(())
}

/// The person's `code-review` copy in `~/.agents/skills`, which Codex, Cursor and Pi read.
const AGENTS_COPY: &str = ".agents/skills/code-review";

/// An edit to a tracked copy that held the head becomes the head on the next observation,
/// adopted from that copy, whose sources all take it as Kitling's again; automatic delivery
/// takes it to Claude Code, after which nothing needs attention and no copy is the user's own.
#[test]
fn an_edit_to_a_tracked_copy_holding_the_head_is_adopted_and_delivered()
-> Result<(), Box<dyn Error>> {
    let fixture = Delivered::adopted(AGENTS_COPY, LIBRARY_SKILL)?;
    fixture.assert_sources_hold_the_head(AGENTS_COPY)?;
    fs::write(
        fixture.home_copy(AGENTS_COPY).join("SKILL.md"),
        EDITED_SKILL,
    )?;
    fixture.observe()?;

    assert_eq!(fixture.library_text()?, EDITED_SKILL);
    let resource = fixture.resource()?;
    let origins = revision_origins(fixture.library.path(), resource.id.as_str())?;
    assert_eq!(
        origins.len(),
        2,
        "the old head stays in the history: {origins:?}"
    );
    // Adopted from the copy, as its first version was (the temporary home's path is resolved
    // through a link on some systems, so the recorded path is compared, not spelled out).
    assert!(
        matches!(origins[0], Some(RevisionOrigin::AdoptedFromSource { .. })),
        "{origins:?}"
    );
    assert_eq!(origins[0], origins[1]);
    fixture.assert_sources_hold_the_head(AGENTS_COPY)?;
    assert!(fixture.detail()?.taken_copies.is_empty());

    assert!(fixture.deliver()? > 0);
    assert_eq!(fixture.copy_text(HarnessId::ClaudeCode)?, EDITED_SKILL);
    assert_eq!(
        fs::read_to_string(fixture.home_copy(AGENTS_COPY).join("SKILL.md"))?,
        EDITED_SKILL
    );
    assert_eq!(fixture.observe()?.attention_count, 0);
    assert!(fixture.detail()?.taken_copies.is_empty());
    Ok(())
}

const ORCA_COPY: &str = ".agents/skills/orca-computer-use";
const ORCA_VERSIONS: [&str; 3] = [
    "---\nname: orca-computer-use\ndescription: Use the computer through Orca\n---\n\n# Orca computer use\n\nVersion 1.\n",
    "---\nname: orca-computer-use\ndescription: Use the computer through Orca\n---\n\n# Orca computer use\n\nVersion 2.\n",
    "---\nname: orca-computer-use\ndescription: Use the computer through Orca\n---\n\n# Orca computer use\n\nVersion 3.\n",
];

/// Another app (Orca) keeps its own skill up to date in `~/.agents/skills`, which Codex, Cursor
/// and Pi read; Kitling adopted it and delivered it to Claude Code. Each update the app writes
/// becomes the Library's version and reaches Claude Code, and nothing needs attention.
#[test]
fn an_app_updating_its_skill_in_a_shared_folder_updates_every_harness() -> Result<(), Box<dyn Error>>
{
    let fixture = Delivered::adopted(ORCA_COPY, ORCA_VERSIONS[0])?;
    let harnesses = fixture
        .resource()?
        .sources
        .iter()
        .map(|source| source.harness)
        .collect::<Vec<_>>();
    for harness in [HarnessId::Codex, HarnessId::Cursor, HarnessId::Pi] {
        assert!(harnesses.contains(&harness), "{harness:?}: {harnesses:?}");
    }
    assert_eq!(fixture.copy_text(HarnessId::ClaudeCode)?, ORCA_VERSIONS[0]);

    for version in &ORCA_VERSIONS[1..] {
        fs::write(fixture.home_copy(ORCA_COPY).join("SKILL.md"), version)?;
        fixture.observe()?;
        fixture.deliver()?;

        assert_eq!(fixture.library_text()?, *version);
        assert_eq!(fixture.copy_text(HarnessId::ClaudeCode)?, *version);
        assert_eq!(fixture.observe()?.attention_count, 0);
        assert!(fixture.detail()?.taken_copies.is_empty());
    }
    Ok(())
}

/// A tracked source recorded before Kitling kept the bytes it last read there: the first
/// observation only records them, so an edit seen then is the person's own copy, while once
/// the head was recorded there a later edit is adopted.
#[test]
fn a_source_from_before_observed_bytes_is_recorded_before_an_edit_is_adopted()
-> Result<(), Box<dyn Error>> {
    let edited_first = Delivered::adopted(AGENTS_COPY, LIBRARY_SKILL)?;
    edited_first.forget_observed_digests()?;
    fs::write(
        edited_first.home_copy(AGENTS_COPY).join("SKILL.md"),
        EDITED_SKILL,
    )?;
    edited_first.observe()?;
    assert_eq!(
        edited_first.library_text()?,
        LIBRARY_SKILL,
        "nothing adopted"
    );
    let edited_digest = harnesses::fingerprint::bundle_fingerprint(
        &harnesses::folder_import::read_copy(&edited_first.home_copy(AGENTS_COPY))?
            .into_iter()
            .map(|file| file.manifest)
            .collect::<Vec<_>>(),
    );
    assert!(
        edited_first
            .resource()?
            .sources
            .iter()
            .all(|source| source.observed_digest.as_deref() == Some(edited_digest.as_str()))
    );
    edited_first.deliver()?;
    assert_eq!(
        fs::read_to_string(edited_first.home_copy(AGENTS_COPY).join("SKILL.md"))?,
        EDITED_SKILL,
        "never written over"
    );

    let recorded_first = Delivered::adopted(AGENTS_COPY, LIBRARY_SKILL)?;
    recorded_first.forget_observed_digests()?;
    recorded_first.observe()?;
    assert_eq!(recorded_first.library_text()?, LIBRARY_SKILL);
    recorded_first.assert_sources_hold_the_head(AGENTS_COPY)?;
    fs::write(
        recorded_first.home_copy(AGENTS_COPY).join("SKILL.md"),
        EDITED_SKILL,
    )?;
    recorded_first.observe()?;
    assert_eq!(recorded_first.library_text()?, EDITED_SKILL);
    recorded_first.assert_sources_hold_the_head(AGENTS_COPY)?;
    Ok(())
}

/// An edit adding an executable script to a tracked copy raises a permission question, so it
/// is never adopted on its own: the copy stays the person's own, never written over.
#[cfg(unix)]
#[test]
fn an_edit_adding_a_script_to_a_tracked_copy_is_not_adopted() -> Result<(), Box<dyn Error>> {
    use std::os::unix::fs::PermissionsExt as _;

    let fixture = Delivered::adopted(AGENTS_COPY, LIBRARY_SKILL)?;
    let script = fixture.home_copy(AGENTS_COPY).join("scripts/review.sh");
    fs::create_dir_all(script.parent().ok_or("no scripts folder")?)?;
    fs::write(&script, "#!/bin/sh\necho review\n")?;
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755))?;
    fixture.observe()?;

    assert_eq!(fixture.library_text()?, LIBRARY_SKILL, "nothing adopted");
    assert_eq!(fixture.resource()?.files.len(), 1);
    fixture.deliver()?;
    assert!(script.is_file(), "never written over");
    let detail = fixture.detail()?;
    let [copy] = detail.taken_copies.as_slice() else {
        return Err(format!("one taken copy: {:?}", detail.taken_copies).into());
    };
    assert_eq!(copy.reason, TakenCopyReason::OwnEdits);
    assert!(
        same_path(Path::new(&copy.path), &fixture.home_copy(AGENTS_COPY)),
        "{copy:?}"
    );
    Ok(())
}

/// A tracked copy and a delivered copy edited differently in one pass: both sides claim the
/// next version, so neither is adopted and both are the person's own.
#[test]
fn a_tracked_and_a_delivered_copy_edited_differently_adopt_neither() -> Result<(), Box<dyn Error>> {
    let fixture = Delivered::adopted(AGENTS_COPY, LIBRARY_SKILL)?;
    let claude = fixture
        .receipt(HarnessId::ClaudeCode)?
        .ok_or("no Claude Code receipt")?;
    fs::write(
        Path::new(&claude.artifact_root).join("SKILL.md"),
        USER_SKILL,
    )?;
    fs::write(
        fixture.home_copy(AGENTS_COPY).join("SKILL.md"),
        EDITED_SKILL,
    )?;
    fixture.observe()?;

    assert_eq!(fixture.library_text()?, LIBRARY_SKILL, "nothing adopted");
    assert_eq!(
        fixture
            .receipt(HarnessId::ClaudeCode)?
            .map(|receipt| receipt.status),
        Some(InstallationStatus::Modified)
    );
    fixture.deliver()?;
    assert_eq!(fixture.copy_text(HarnessId::ClaudeCode)?, USER_SKILL);
    assert_eq!(
        fs::read_to_string(fixture.home_copy(AGENTS_COPY).join("SKILL.md"))?,
        EDITED_SKILL
    );
    assert_eq!(fixture.detail()?.taken_copies.len(), 2);
    Ok(())
}
