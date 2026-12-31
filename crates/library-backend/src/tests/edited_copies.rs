//! A copy Kitling delivered or adopted that someone edited in its harness.

use super::*;
use crate::edit_flow::{EDIT_QUIET_PERIOD, EditFlow};
use domain::installation::{InstallationReceipt, InstallationStatus};
use domain::revision::RevisionOrigin;
use engine::read_models::{
    LibraryStatusReadModel, ResourceDetail, SettlingEdits, ShownFiles, TakenCopyReason,
};
use std::error::Error;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;
use storage::test_support::revision_origins;

const LIBRARY_SKILL: &str =
    "---\nname: code-review\ndescription: Library review\n---\n\n# Library review\n";
const EDITED_SKILL: &str =
    "---\nname: code-review\ndescription: Library review\n---\n\n# Library review, edited\n";
const USER_SKILL: &str =
    "---\nname: code-review\ndescription: Library review\n---\n\n# My own review\n";

struct Delivered {
    library: tempfile::TempDir,
    home: tempfile::TempDir,
    backend: SqliteLibraryBackend,
    coordinator: LibraryCoordinator<SqliteLibraryBackend>,
    clock: Arc<AtomicU64>,
    agent_writes: Arc<AtomicBool>,
}

fn backend(
    library: &Path,
    home: &Path,
    clock: &Arc<AtomicU64>,
    agent_writes: &Arc<AtomicBool>,
) -> SqliteLibraryBackend {
    let (clock, agent_writes) = (Arc::clone(clock), Arc::clone(agent_writes));
    SqliteLibraryBackend::new(library, installed_home_environment(home))
        .with_trash_folder(home.join("Trash"))
        .with_edit_flow(
            EditFlow::default()
                .with_clock(move || Duration::from_secs(clock.load(Ordering::SeqCst)))
                .with_agent_writes(move || agent_writes.load(Ordering::SeqCst)),
        )
}

impl Delivered {
    fn new() -> Result<Self, Box<dyn Error>> {
        Self::with_resource(|library| {
            ResourceAuthoring::default().create_resource(
                library,
                CreateResourceInput {
                    description: "Library review".to_owned(),
                    invocation_policy: domain::resource::InvocationPolicy {
                        allow_model_invocation: true,
                        ..domain::resource::InvocationPolicy::default()
                    },
                    ..skill_input("code-review", LIBRARY_SKILL)
                },
            )?;
            Ok(())
        })
    }

    fn with_resource(
        create: impl FnOnce(&Path) -> Result<(), Box<dyn Error>>,
    ) -> Result<Self, Box<dyn Error>> {
        let library = tempdir()?;
        let home = tempdir()?;
        for root in [".claude", ".codex", ".cursor", ".agents"] {
            fs::create_dir_all(home.path().join(root).join("skills"))?;
        }
        create(library.path())?;
        let clock = Arc::new(AtomicU64::new(0));
        let agent_writes = Arc::new(AtomicBool::new(true));
        let backend = backend(library.path(), home.path(), &clock, &agent_writes);
        let coordinator = test_coordinator(backend.clone());
        let fixture = Self {
            library,
            home,
            backend,
            coordinator,
            clock,
            agent_writes,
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

    fn adopted(copy: &str, content: &str) -> Result<Self, Box<dyn Error>> {
        let library = tempdir()?;
        let home = tempdir()?;
        for root in [".claude", ".codex", ".cursor", ".agents", ".pi/agent"] {
            fs::create_dir_all(home.path().join(root).join("skills"))?;
        }
        let copy = home.path().join(copy);
        fs::create_dir_all(&copy)?;
        fs::write(copy.join("SKILL.md"), content)?;
        let clock = Arc::new(AtomicU64::new(0));
        let agent_writes = Arc::new(AtomicBool::new(true));
        let backend = backend(library.path(), home.path(), &clock, &agent_writes);
        let coordinator = test_coordinator(backend.clone());
        let fixture = Self {
            library,
            home,
            backend,
            coordinator,
            clock,
            agent_writes,
        };
        let (_, result) = fixture.coordinator.observe_sources()?;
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
        assert_eq!(
            fixture.detail()?.taken_copies,
            [] as [engine::read_models::TakenCopy; 0]
        );
        Ok(fixture)
    }

    fn observe(&self) -> Result<LibraryStatusReadModel, Box<dyn Error>> {
        Ok(self.observation()?.0)
    }

    fn observation(
        &self,
    ) -> Result<(LibraryStatusReadModel, Option<SettlingEdits>), Box<dyn Error>> {
        let (read_model, result) = self.coordinator.observe_sources()?;
        Ok((read_model, result.settling_edits))
    }

    fn wait(&self, seconds: u64) {
        self.clock.fetch_add(seconds, Ordering::SeqCst);
    }

    fn observe_after_quiet(&self) -> Result<LibraryStatusReadModel, Box<dyn Error>> {
        self.observe()?;
        self.wait(EDIT_QUIET_PERIOD.as_secs());
        self.observe()
    }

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
        self.coordinator.mutate(mutation)?;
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

    fn detail(&self) -> Result<ResourceDetail, Box<dyn Error>> {
        self.coordinator.review(&self.resource()?.id)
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
        Ok(fs::read_to_string(self.copy(harness)?.join("SKILL.md"))?)
    }

    fn copy(&self, harness: HarnessId) -> Result<PathBuf, Box<dyn Error>> {
        Ok(PathBuf::from(
            self.receipt(harness)?.ok_or("no receipt")?.artifact_root,
        ))
    }

    fn edit_copy(&self, harness: HarnessId, content: &str) -> Result<(), Box<dyn Error>> {
        fs::write(self.copy(harness)?.join("SKILL.md"), content)?;
        Ok(())
    }

    fn version_count(&self) -> Result<usize, Box<dyn Error>> {
        Ok(revision_origins(self.library.path(), self.resource()?.id.as_str())?.len())
    }

    fn status(&self, harness: HarnessId) -> Result<Option<InstallationStatus>, Box<dyn Error>> {
        Ok(self.receipt(harness)?.map(|receipt| receipt.status))
    }

    fn question(&self, harness: HarnessId) -> Result<TakenCopyReason, Box<dyn Error>> {
        let target = self
            .receipt(harness)?
            .ok_or("no receipt")?
            .target_id
            .to_string();
        let detail = self.detail()?;
        Ok(detail
            .taken_copies
            .iter()
            .find(|copy| copy.target_ids.contains(&target))
            .ok_or_else(|| format!("no taken copy there: {:?}", detail.taken_copies))?
            .reason
            .clone())
    }

    fn edit_library(&self, content: &str) -> Result<(), Box<dyn Error>> {
        let resource = self.resource()?;
        self.mutate(LibraryMutation::UpdateResource {
            input: UpdateResourceInput::of(&resource, content.to_owned()),
            precondition: current_precondition(&self.coordinator, &resource.id)?,
        })
    }

    /// Marks Cursor's receipt `Modified` without an observation pass, so a test drives
    /// `SyncCopies`, `ExcludeTarget` and the race hooks itself.
    fn both_edited_waiting() -> Result<Self, Box<dyn Error>> {
        let fixture = Self::new()?;
        fixture.edit_library(EDITED_SKILL)?;
        fs::write(fixture.cursor_copy().join("SKILL.md"), USER_SKILL)?;
        let mut snapshot = load_test_snapshot(fixture.library.path())?;
        for receipt in &mut snapshot.installation_receipts {
            if receipt.harness == HarnessId::Cursor && receipt.scope == Scope::User {
                receipt.status = InstallationStatus::Modified;
            }
        }
        LibraryStore::open(fixture.library.path())?
            .publish_authoritative_snapshot(&snapshot, "seed-modified-for-test")?;
        assert_eq!(
            fixture.status(HarnessId::Cursor)?,
            Some(InstallationStatus::Modified)
        );
        Ok(fixture)
    }

    fn home_copy(&self, copy: &str) -> PathBuf {
        self.home.path().join(copy)
    }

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

#[test]
fn a_copy_saved_again_while_its_edit_is_taken_in_is_never_overwritten() -> Result<(), Box<dyn Error>>
{
    let fixture = Delivered::new()?;
    // Frontmatter Kitling writes differently, so taking the edit in also rewrites the copy.
    let reordered = EDITED_SKILL.replacen(
        "name: code-review\n",
        "disable-model-invocation: false\nname: code-review\n",
        1,
    );
    assert_ne!(reordered, EDITED_SKILL);
    fixture.edit_copy(HarnessId::ClaudeCode, &reordered)?;
    fixture.observe()?;
    let newer = format!("{reordered}\nSaved again.\n");
    let path = fixture.copy(HarnessId::ClaudeCode)?.join("SKILL.md");
    let write = (path.clone(), newer.clone());
    fixture
        .backend
        .on_copy_sync(CopySyncHookPoint::AfterSave, move || {
            let _ = fs::write(&write.0, &write.1);
        });
    fixture.wait(EDIT_QUIET_PERIOD.as_secs());
    fixture.observe()?;
    assert_ne!(
        fixture.library_text()?,
        LIBRARY_SKILL,
        "the edit was taken in"
    );
    assert_eq!(fs::read_to_string(&path)?, newer);
    Ok(())
}

#[test]
fn an_edit_whose_limits_cannot_be_read_waits_for_the_next_check() -> Result<(), Box<dyn Error>> {
    let fixture = Delivered::new()?;
    fixture.edit_copy(HarnessId::ClaudeCode, EDITED_SKILL)?;
    fixture.observe()?;
    fixture.wait(EDIT_QUIET_PERIOD.as_secs());
    fixture.backend.inject_failure(FailurePoint::EditLimitsRead);
    fixture.observe()?;
    let path = fixture.copy(HarnessId::ClaudeCode)?.join("SKILL.md");
    assert_eq!(fixture.library_text()?, LIBRARY_SKILL);
    assert_eq!(fs::read_to_string(&path)?, EDITED_SKILL);

    fixture.observe()?;
    assert_eq!(fixture.library_text()?, EDITED_SKILL);
    Ok(())
}

#[test]
fn a_version_without_a_file_takes_it_out_of_every_delivered_copy() -> Result<(), Box<dyn Error>> {
    let fixture = Delivered::new()?;
    let dropped = "references/notes.md";
    let claude = fixture.copy(HarnessId::ClaudeCode)?;
    fs::create_dir_all(claude.join("references"))?;
    fs::write(claude.join(dropped), "# Notes\n")?;
    fixture.observe_after_quiet()?;
    fixture.deliver()?;
    let cursor = fixture.copy(HarnessId::Cursor)?;
    assert!(cursor.join(dropped).exists());

    fs::remove_file(claude.join(dropped))?;
    fixture.observe_after_quiet()?;
    assert!(fixture.deliver()? > 0, "it is an ordinary update");
    assert!(!cursor.join(dropped).exists());
    assert_eq!(
        fixture.status(HarnessId::Cursor)?,
        Some(InstallationStatus::InSync)
    );
    Ok(())
}

#[test]
fn delivery_never_writes_over_an_edit_that_is_not_saved_yet() -> Result<(), Box<dyn Error>> {
    for observed in [false, true] {
        let fixture = Delivered::new()?;
        fixture.edit_copy(HarnessId::ClaudeCode, EDITED_SKILL)?;
        if observed {
            fixture.observe()?;
        }
        assert_eq!(fixture.deliver()?, 0, "observed: {observed}");
        assert_eq!(fixture.copy_text(HarnessId::ClaudeCode)?, EDITED_SKILL);

        fixture.observe_after_quiet()?;
        assert_eq!(fixture.library_text()?, EDITED_SKILL, "then it is taken in");
        assert!(fixture.deliver()? > 0, "and reaches the other harnesses");
    }
    Ok(())
}

#[test]
fn an_edit_to_kitlings_copy_becomes_a_version_after_a_quiet_period_and_reaches_every_harness()
-> Result<(), Box<dyn Error>> {
    let fixture = Delivered::new()?;
    fixture.edit_copy(HarnessId::ClaudeCode, EDITED_SKILL)?;
    let (status, settling) = fixture.observation()?;
    assert_eq!(fixture.library_text()?, LIBRARY_SKILL, "not taken in yet");
    assert_eq!(
        fixture.status(HarnessId::ClaudeCode)?,
        Some(InstallationStatus::InSync),
        "nothing waits for the user while it settles"
    );
    assert_eq!(status.attention_count, 0);
    let settling = settling.ok_or("the edit settles")?;
    assert_eq!(settling.due_in, EDIT_QUIET_PERIOD);
    assert!(
        settling.paths.iter().any(|path| same_path(
            path,
            &fixture.copy(HarnessId::ClaudeCode).unwrap_or_default()
        )),
        "{settling:?}"
    );

    fixture.wait(EDIT_QUIET_PERIOD.as_secs() - 1);
    assert_eq!(
        fixture.observation()?.1.map(|settling| settling.due_in),
        Some(Duration::from_secs(1))
    );
    assert_eq!(fixture.library_text()?, LIBRARY_SKILL);
    fixture.wait(1);
    let (_, settling) = fixture.observation()?;
    assert_eq!(settling, None);

    assert_eq!(fixture.library_text()?, EDITED_SKILL);
    let resource = fixture.resource()?;
    let origins = revision_origins(fixture.library.path(), resource.id.as_str())?;
    assert_eq!(origins.len(), 2, "the old head stays: {origins:?}");
    assert!(
        matches!(
            &origins[0],
            Some(RevisionOrigin::EditedInHarness { harness: HarnessId::ClaudeCode, path })
                if path.starts_with("~/.claude/") && path.ends_with("code-review")
        ),
        "{origins:?}"
    );
    assert_eq!(
        fixture.status(HarnessId::ClaudeCode)?,
        Some(InstallationStatus::InSync)
    );
    assert_eq!(
        fixture.detail()?.taken_copies,
        [] as [engine::read_models::TakenCopy; 0]
    );
    let CommandResult::Page { page, .. } =
        fixture
            .coordinator
            .execute(LibraryCommand::ReadResourcePage {
                generation: fixture.coordinator.current_generation()?,
                request: ResourcePageRequest::new(0, 10, "", None),
            })?
    else {
        return Err("resource page did not complete".into());
    };
    assert_eq!(
        page.entries[0].edited_in.map(|edited| edited.harness),
        Some(HarnessId::ClaudeCode)
    );

    assert!(fixture.deliver()? > 0);
    for harness in [HarnessId::Codex, HarnessId::Cursor, HarnessId::ClaudeCode] {
        assert_eq!(fixture.copy_text(harness)?, EDITED_SKILL, "{harness:?}");
    }
    assert_eq!(fixture.observe()?.attention_count, 0);
    Ok(())
}

#[test]
fn a_burst_of_saves_makes_one_version() -> Result<(), Box<dyn Error>> {
    let fixture = Delivered::new()?;
    fixture.edit_copy(HarnessId::ClaudeCode, USER_SKILL)?;
    fixture.observe()?;
    fixture.wait(20);
    fixture.edit_copy(HarnessId::ClaudeCode, EDITED_SKILL)?;
    fixture.observe()?;
    fixture.wait(20);
    fixture.observe()?;
    assert_eq!(
        fixture.library_text()?,
        LIBRARY_SKILL,
        "40 s, but 20 s quiet"
    );
    fixture.wait(10);
    fixture.observe()?;

    assert_eq!(fixture.library_text()?, EDITED_SKILL);
    assert_eq!(fixture.version_count()?, 2, "one version for the burst");
    assert!(
        !LibraryStore::open(fixture.library.path())?.revision_holds_file(
            &fixture.resource()?.id,
            &harnesses::fingerprint::sha256(USER_SKILL.as_bytes()),
        )?,
        "the first save is never a version"
    );
    Ok(())
}

#[test]
fn leftovers_and_line_endings_are_no_edit() -> Result<(), Box<dyn Error>> {
    let fixture = Delivered::new()?;
    let copy = fixture.copy(HarnessId::ClaudeCode)?;
    fs::write(copy.join(".DS_Store"), b"\0\0\0\x01Bud1")?;
    fs::create_dir_all(copy.join("scripts/__pycache__"))?;
    fs::write(
        copy.join("scripts/__pycache__/run.cpython-312.pyc"),
        b"\x0d\x0d",
    )?;
    fixture.edit_copy(HarnessId::ClaudeCode, &LIBRARY_SKILL.replace('\n', "\r\n"))?;

    let (status, settling) = fixture.observation()?;
    assert_eq!(settling, None);
    fixture.wait(EDIT_QUIET_PERIOD.as_secs());
    fixture.observe()?;
    assert_eq!(status.attention_count, 0);
    assert_eq!(fixture.version_count()?, 1);
    assert_eq!(
        fixture.status(HarnessId::ClaudeCode)?,
        Some(InstallationStatus::InSync)
    );
    assert_eq!(
        fixture.detail()?.taken_copies,
        [] as [engine::read_models::TakenCopy; 0]
    );
    Ok(())
}

#[test]
fn an_edit_adding_a_capability_field_arrives_not_allowed() -> Result<(), Box<dyn Error>> {
    let fixture = Delivered::new()?;
    let with_tools = "---\nname: code-review\ndescription: Library review\nallowed-tools: Bash\n---\n\n# Library review\n";
    fixture.edit_copy(HarnessId::ClaudeCode, with_tools)?;
    fixture.observe_after_quiet()?;

    assert_eq!(fixture.library_text()?, with_tools);
    let detail = fixture.detail()?;
    assert_eq!(detail.awaiting_approval, 1, "the field waits for Allow");
    fixture.deliver()?;
    assert!(
        !fixture
            .copy_text(HarnessId::Codex)?
            .contains("allowed-tools"),
        "not delivered before it is allowed"
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn an_edit_adding_a_script_is_taken_in_with_its_mode() -> Result<(), Box<dyn Error>> {
    use std::os::unix::fs::PermissionsExt as _;

    let fixture = Delivered::new()?;
    let script = fixture
        .copy(HarnessId::ClaudeCode)?
        .join("scripts/review.sh");
    fs::create_dir_all(script.parent().ok_or("no scripts folder")?)?;
    fs::write(&script, "#!/bin/sh\necho review\n")?;
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755))?;
    fixture.observe_after_quiet()?;

    let resource = fixture.resource()?;
    assert!(
        resource
            .files
            .iter()
            .any(|file| file.relative_path == "scripts/review.sh" && file.executable),
        "{:?}",
        resource.files
    );
    fixture.deliver()?;
    let delivered = fixture.copy(HarnessId::Codex)?.join("scripts/review.sh");
    assert_eq!(fs::metadata(delivered)?.permissions().mode() & 0o111, 0o111);
    Ok(())
}

const COMMAND: &str = "Review the pull request.\n";

#[test]
fn an_edit_to_a_copy_that_holds_less_keeps_what_it_cannot_hold() -> Result<(), Box<dyn Error>> {
    let fixture = Delivered::with_resource(|library| {
        ResourceAuthoring::default().create_resource(
            library,
            CreateResourceInput {
                kind: ResourceKind::Command,
                description: "Review a pull request".to_owned(),
                ..skill_input("review-pr", COMMAND)
            },
        )?;
        Ok(())
    })?;
    let command_file = fixture.home.path().join(".cursor/commands/review-pr.md");
    let library = fixture.resource()?.entrypoint_content.clone();
    let delivered = fs::read_to_string(&command_file)?;
    assert!(
        !delivered.contains("description"),
        "library: {library:?}, cursor: {delivered:?}"
    );
    assert!(
        !fixture
            .home
            .path()
            .join(".codex/prompts/review-pr.md")
            .exists(),
        "deprecated ~/.codex/prompts receives no delivered Command"
    );
    fs::write(&command_file, "Review the pull request, then test it.\n")?;
    fixture.observe_after_quiet()?;

    let resource = fixture.resource()?;
    assert_eq!(resource.description, "Review a pull request");
    assert_eq!(
        resource.entrypoint_content,
        library.replace(
            "Review the pull request.",
            "Review the pull request, then test it."
        )
    );
    assert!(matches!(
        &revision_origins(fixture.library.path(), resource.id.as_str())?[0],
        Some(RevisionOrigin::EditedInHarness {
            harness: HarnessId::Cursor,
            ..
        })
    ));
    assert_eq!(
        fixture.detail()?.taken_copies,
        [] as [engine::read_models::TakenCopy; 0]
    );
    Ok(())
}

#[test]
fn an_edit_and_a_newer_version_changing_one_file_is_saved_and_overwritten()
-> Result<(), Box<dyn Error>> {
    let fixture = Delivered::new()?;
    fixture.edit_library(EDITED_SKILL)?;
    let resource_id = fixture.resource()?.id.clone();
    let head_before = LibraryStore::open(fixture.library.path())?
        .resource_head(&resource_id)?
        .ok_or("head missing")?;
    let published_before = LibraryStore::open(fixture.library.path())?
        .resource_revisions(resource_id.as_str(), 10)?
        .len();
    fs::write(fixture.cursor_copy().join("SKILL.md"), USER_SKILL)?;
    fixture.observe_after_quiet()?;

    assert_eq!(fixture.library_text()?, EDITED_SKILL, "head stays");
    assert_eq!(
        fixture.copy_text(HarnessId::Cursor)?,
        EDITED_SKILL,
        "Cursor overwritten with head"
    );
    assert_eq!(
        fixture.status(HarnessId::Cursor)?,
        Some(InstallationStatus::InSync)
    );

    let mut store = LibraryStore::open(fixture.library.path())?;
    assert_eq!(
        store.resource_head(&resource_id)?,
        Some(head_before.clone())
    );
    assert_eq!(
        store.resource_revisions(resource_id.as_str(), 10)?.len(),
        published_before
    );
    let history = store.resource_revision_history(resource_id.as_str(), 10)?;
    let saved = history
        .iter()
        .filter(|revision| revision.is_saved_copy())
        .collect::<Vec<_>>();
    assert_eq!(saved.len(), 1, "one saved copy: {history:?}");
    assert_eq!(saved[0].parents.as_slice(), &[head_before.revision_id]);
    assert!(store.revision_holds_file(
        &resource_id,
        &harnesses::fingerprint::sha256(USER_SKILL.as_bytes()),
    )?);

    let detail = fixture.detail()?;
    assert!(detail.taken_copies.is_empty(), "{:?}", detail.taken_copies);
    assert_eq!(detail.recent_saved_copies.len(), 1);
    assert_eq!(detail.recent_saved_copies[0].harness, HarnessId::Cursor);
    assert_eq!(
        detail.recent_saved_copies[0].revision_id,
        *saved[0].revision_id()
    );
    fixture.deliver()?;
    assert_eq!(fixture.copy_text(HarnessId::Codex)?, EDITED_SKILL);
    Ok(())
}

#[test]
fn an_edit_to_an_older_render_with_invocation_keys_is_saved_and_overwritten()
-> Result<(), Box<dyn Error>> {
    let fixture = Delivered::with_resource(|library| {
        ResourceAuthoring::default().create_resource(
            library,
            CreateResourceInput {
                description: "Library review".to_owned(),
                ..skill_input("code-review", LIBRARY_SKILL)
            },
        )?;
        Ok(())
    })?;
    let delivered = fixture.copy_text(HarnessId::Cursor)?;
    assert_ne!(delivered, LIBRARY_SKILL, "Cursor's render adds its key");
    fixture.edit_library(EDITED_SKILL)?;
    let resource_id = fixture.resource()?.id.clone();
    let head_before = LibraryStore::open(fixture.library.path())?
        .resource_head(&resource_id)?
        .ok_or("head missing")?;
    fs::write(
        fixture.cursor_copy().join("SKILL.md"),
        delivered.replace("# Library review", "# My own review"),
    )?;
    fixture.observe_after_quiet()?;

    assert_eq!(fixture.library_text()?, EDITED_SKILL, "head stays");
    assert!(
        fixture
            .copy_text(HarnessId::Cursor)?
            .contains("# Library review, edited"),
        "Cursor overwritten with newer head render"
    );
    let mut store = LibraryStore::open(fixture.library.path())?;
    assert_eq!(store.resource_head(&resource_id)?, Some(head_before));
    assert_eq!(
        store
            .resource_revision_history(resource_id.as_str(), 10)?
            .into_iter()
            .filter(domain::revision::ResourceRevision::is_saved_copy)
            .count(),
        1
    );
    assert!(
        store.revision_holds_file(
            &resource_id,
            &harnesses::fingerprint::sha256(USER_SKILL.as_bytes()),
        )?,
        "saved in Library form (without harness invocation key)"
    );
    assert!(fixture.detail()?.taken_copies.is_empty());
    Ok(())
}

#[test]
fn an_edit_and_a_newer_version_changing_different_files_merge() -> Result<(), Box<dyn Error>> {
    let fixture = Delivered::new()?;
    fixture.edit_library(EDITED_SKILL)?;
    fs::write(fixture.cursor_copy().join("notes.md"), "# Notes\n")?;
    fixture.observe_after_quiet()?;

    assert_eq!(fixture.library_text()?, EDITED_SKILL);
    let resource = fixture.resource()?;
    assert!(
        resource
            .files
            .iter()
            .any(|file| file.relative_path == "notes.md"),
        "{:?}",
        resource.files
    );
    assert_eq!(
        fixture.detail()?.taken_copies,
        [] as [engine::read_models::TakenCopy; 0]
    );
    fixture.deliver()?;
    assert_eq!(fixture.copy_text(HarnessId::Cursor)?, EDITED_SKILL);
    assert!(fixture.copy(HarnessId::Codex)?.join("notes.md").is_file());
    Ok(())
}

#[test]
fn copies_edited_differently_are_both_saved_and_overwritten() -> Result<(), Box<dyn Error>> {
    let fixture = Delivered::new()?;
    let resource_id = fixture.resource()?.id.clone();
    let head_before = LibraryStore::open(fixture.library.path())?
        .resource_head(&resource_id)?
        .ok_or("head missing")?;
    let published_before = LibraryStore::open(fixture.library.path())?
        .resource_revisions(resource_id.as_str(), 10)?
        .len();
    fixture.edit_copy(HarnessId::ClaudeCode, EDITED_SKILL)?;
    fixture.edit_copy(HarnessId::Cursor, USER_SKILL)?;
    let status = fixture.observe_after_quiet()?;

    assert_eq!(fixture.library_text()?, LIBRARY_SKILL, "head unchanged");
    assert_eq!(fixture.copy_text(HarnessId::ClaudeCode)?, LIBRARY_SKILL);
    assert_eq!(fixture.copy_text(HarnessId::Cursor)?, LIBRARY_SKILL);
    assert_eq!(
        fixture.status(HarnessId::ClaudeCode)?,
        Some(InstallationStatus::InSync)
    );
    assert_eq!(
        fixture.status(HarnessId::Cursor)?,
        Some(InstallationStatus::InSync)
    );
    assert_eq!(status.attention_count, 0);

    let mut store = LibraryStore::open(fixture.library.path())?;
    assert_eq!(store.resource_head(&resource_id)?, Some(head_before));
    assert_eq!(
        store.resource_revisions(resource_id.as_str(), 10)?.len(),
        published_before
    );
    let history = store.resource_revision_history(resource_id.as_str(), 10)?;
    let saved = history
        .iter()
        .filter(|revision| revision.is_saved_copy())
        .collect::<Vec<_>>();
    assert_eq!(saved.len(), 2, "two saved copies: {history:?}");
    let harnesses = saved
        .iter()
        .filter_map(|revision| match revision.origin() {
            Some(RevisionOrigin::SavedFromHarness { harness, .. }) => Some(*harness),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert!(harnesses.contains(&HarnessId::ClaudeCode), "{harnesses:?}");
    assert!(harnesses.contains(&HarnessId::Cursor), "{harnesses:?}");
    assert!(store.revision_holds_file(
        &resource_id,
        &harnesses::fingerprint::sha256(EDITED_SKILL.as_bytes()),
    )?);
    assert!(store.revision_holds_file(
        &resource_id,
        &harnesses::fingerprint::sha256(USER_SKILL.as_bytes()),
    )?);
    assert!(
        history
            .iter()
            .all(|revision| !matches!(revision.origin(), Some(RevisionOrigin::Restored { .. }))),
        "no Restored row: {history:?}"
    );
    let detail = fixture.detail()?;
    assert!(detail.taken_copies.is_empty(), "{:?}", detail.taken_copies);
    assert_eq!(detail.recent_saved_copies.len(), 2);
    Ok(())
}

const BROKEN_SKILL: &str = "---\nname: code-review\ndescription: [Library review\n";

#[test]
fn an_unreadable_copy_is_left_alone_without_backup_or_trash() -> Result<(), Box<dyn Error>> {
    let fixture = Delivered::new()?;
    let resource_id = fixture.resource()?.id.clone();
    fixture.edit_copy(HarnessId::ClaudeCode, BROKEN_SKILL)?;
    fixture.observe_after_quiet()?;

    assert_eq!(fixture.library_text()?, LIBRARY_SKILL);
    assert_eq!(fixture.copy_text(HarnessId::ClaudeCode)?, BROKEN_SKILL);
    assert_eq!(
        fixture.status(HarnessId::ClaudeCode)?,
        Some(InstallationStatus::Modified)
    );
    assert_eq!(
        fixture.question(HarnessId::ClaudeCode)?,
        TakenCopyReason::Unreadable("its frontmatter isn't valid".to_owned())
    );
    let claude = fixture
        .receipt(HarnessId::ClaudeCode)?
        .ok_or("no receipt")?;
    assert_backend_refused(
        &fixture.coordinator.execute(LibraryCommand::Mutate {
            generation: fixture.coordinator.current_generation()?,
            mutation: LibraryMutation::SyncCopies {
                resource_id: resource_id.clone(),
                target_ids: vec![claude.target_id.to_string()],
            },
        }),
        |error| index_conflict(error, "the copy can't be read: its frontmatter isn't valid"),
    );
    assert_eq!(fixture.copy_text(HarnessId::ClaudeCode)?, BROKEN_SKILL);
    assert!(!fixture.home.path().join("Trash/code-review").exists());
    let mut store = LibraryStore::open(fixture.library.path())?;
    assert_eq!(
        store
            .resource_revision_history(resource_id.as_str(), 10)?
            .into_iter()
            .filter(domain::revision::ResourceRevision::is_saved_copy)
            .count(),
        0,
        "no saved copy created for unreadable frontmatter"
    );
    Ok(())
}

#[test]
fn fixing_an_unreadable_copy_takes_it_in() -> Result<(), Box<dyn Error>> {
    let fixture = Delivered::new()?;
    fixture.edit_copy(HarnessId::ClaudeCode, BROKEN_SKILL)?;
    fixture.observe_after_quiet()?;
    fixture.edit_copy(HarnessId::ClaudeCode, EDITED_SKILL)?;
    fixture.observe_after_quiet()?;
    assert_eq!(fixture.library_text()?, EDITED_SKILL);
    assert_eq!(
        fixture.detail()?.taken_copies,
        [] as [engine::read_models::TakenCopy; 0]
    );
    Ok(())
}

#[test]
fn with_agent_writes_off_an_edit_is_saved_and_reverted() -> Result<(), Box<dyn Error>> {
    let fixture = Delivered::new()?;
    let resource_id = fixture.resource()?.id.clone();
    let head_before = LibraryStore::open(fixture.library.path())?
        .resource_head(&resource_id)?
        .ok_or("head missing")?;
    fixture.agent_writes.store(false, Ordering::SeqCst);
    fixture.edit_copy(HarnessId::ClaudeCode, EDITED_SKILL)?;
    let status = fixture.observe_after_quiet()?;

    assert_eq!(fixture.library_text()?, LIBRARY_SKILL, "head unchanged");
    assert_eq!(
        fixture.copy_text(HarnessId::ClaudeCode)?,
        LIBRARY_SKILL,
        "reverted to Kitling's version"
    );
    assert_eq!(
        fixture.status(HarnessId::ClaudeCode)?,
        Some(InstallationStatus::InSync)
    );
    assert_eq!(status.attention_count, 0);

    let mut store = LibraryStore::open(fixture.library.path())?;
    assert_eq!(store.resource_head(&resource_id)?, Some(head_before));
    assert_eq!(
        store
            .resource_revision_history(resource_id.as_str(), 10)?
            .into_iter()
            .filter(domain::revision::ResourceRevision::is_saved_copy)
            .count(),
        1
    );
    assert!(store.revision_holds_file(
        &resource_id,
        &harnesses::fingerprint::sha256(EDITED_SKILL.as_bytes()),
    )?);
    let detail = fixture.detail()?;
    assert!(detail.taken_copies.is_empty(), "{:?}", detail.taken_copies);
    assert_eq!(detail.recent_saved_copies.len(), 1);
    assert_eq!(detail.recent_saved_copies[0].harness, HarnessId::ClaudeCode);
    Ok(())
}

#[test]
fn restoring_a_saved_copy_created_with_agent_writes_off_makes_it_the_head()
-> Result<(), Box<dyn Error>> {
    let fixture = Delivered::new()?;
    let resource_id = fixture.resource()?.id.clone();
    fixture.agent_writes.store(false, Ordering::SeqCst);
    fixture.edit_copy(HarnessId::ClaudeCode, EDITED_SKILL)?;
    fixture.observe_after_quiet()?;
    let detail = fixture.detail()?;
    let [note] = detail.recent_saved_copies.as_slice() else {
        return Err(format!(
            "expected one saved copy note: {:?}",
            detail.recent_saved_copies
        )
        .into());
    };
    fixture.mutate(LibraryMutation::RestoreRevision {
        resource_id,
        revision_id: note.revision_id.clone(),
        expected_head_revision_id: detail.head_revision_id,
    })?;
    assert_eq!(fixture.library_text()?, EDITED_SKILL);
    let after = fixture.detail()?;
    assert!(after.taken_copies.is_empty());
    assert!(
        after.recent_saved_copies.is_empty(),
        "recent_saved_copies clears when the head moves"
    );
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "the edit asks, then trusting the Project takes it in, in one Library"
)]
fn an_edit_in_an_untrusted_project_asks_until_it_is_trusted() -> Result<(), Box<dyn Error>> {
    let fixture = Delivered::new()?;
    let project_root = fixture.home.path().join("comfy-app");
    fs::create_dir_all(project_root.join(".claude/skills"))?;
    let CommandResult::Mutation {
        outcome: MutationOutcome::Project { project_id, .. },
        ..
    } = fixture.coordinator.mutate(LibraryMutation::AddProject {
        input: domain::inputs::AddProjectInput {
            name: "comfy-app".into(),
            path: project_root.display().to_string(),
        },
    })?
    else {
        return Err("project add did not complete".into());
    };
    let resource = fixture.resource()?;
    let target = fixture
        .detail()?
        .targets
        .into_iter()
        .find(|target| {
            target.harness == HarnessId::ClaudeCode
                && target.project_id.as_ref() == Some(&project_id)
        })
        .ok_or("no Claude Code Target in the Project")?;
    let CommandResult::TargetInstallPlan { plan, .. } =
        fixture
            .coordinator
            .execute(LibraryCommand::PrepareInstallPlan {
                generation: fixture.coordinator.current_generation()?,
                resource_id: resource.id.clone(),
                target_id: target.id.to_string(),
                expected_target_root: target
                    .install_root(resource.kind)
                    .to_string_lossy()
                    .into_owned(),
                precondition: current_precondition(&fixture.coordinator, &resource.id)?,
                targets: None,
            })?
    else {
        return Err("no install plan".into());
    };
    fixture.mutate(LibraryMutation::Install {
        plan: Box::new(plan.into_plan()),
    })?;
    let project_copy = fixture
        .receipts()?
        .into_iter()
        .find(|receipt| receipt.harness == HarnessId::ClaudeCode && receipt.scope == Scope::Project)
        .ok_or("no copy in the Project")?;
    fs::write(
        Path::new(&project_copy.artifact_root).join("SKILL.md"),
        EDITED_SKILL,
    )?;
    fixture.observe_after_quiet()?;

    assert_eq!(fixture.library_text()?, LIBRARY_SKILL);
    assert_eq!(
        fs::read_to_string(Path::new(&project_copy.artifact_root).join("SKILL.md"))?,
        EDITED_SKILL,
        "untrusted project copy is left untouched (D6)"
    );
    let mut store = LibraryStore::open(fixture.library.path())?;
    assert_eq!(
        store
            .resource_revision_history(resource.id.as_str(), 10)?
            .into_iter()
            .filter(domain::revision::ResourceRevision::is_saved_copy)
            .count(),
        0,
        "untrusted project bytes never enter Version history (D6)"
    );
    drop(store);
    let detail = fixture.detail()?;
    assert!(detail.recent_saved_copies.is_empty());
    let copy = detail
        .taken_copies
        .iter()
        .find(|copy| {
            copy.target_ids
                .contains(&project_copy.target_id.to_string())
        })
        .ok_or("the Project's copy is listed")?;
    assert_eq!(
        copy.reason,
        TakenCopyReason::UntrustedProject {
            project_id: project_id.clone(),
            project: "comfy-app".to_owned(),
        }
    );

    let CommandResult::ProjectTrust { summary, .. } =
        fixture
            .coordinator
            .execute(LibraryCommand::ReadProjectTrust {
                generation: fixture.coordinator.current_generation()?,
                project_id: project_id.clone(),
            })?
    else {
        return Err("trust summary did not complete".into());
    };
    fixture.mutate(LibraryMutation::TrustProject {
        project_id,
        resources: summary.resources,
        scripts: summary.scripts,
    })?;
    fixture.observe()?;
    assert_eq!(fixture.library_text()?, EDITED_SKILL);
    Ok(())
}

#[test]
fn using_kitlings_version_keeps_the_edited_copy_and_writes_over_it() -> Result<(), Box<dyn Error>> {
    let fixture = Delivered::both_edited_waiting()?;
    let resource_id = fixture.resource()?.id.clone();
    let mut store = LibraryStore::open(fixture.library.path())?;
    let head_before = store
        .resource_head(&resource_id)?
        .ok_or("head missing before take over")?;
    let published_before = store.resource_revisions(resource_id.as_str(), 10)?.len();
    drop(store);

    fixture.mutate(LibraryMutation::SyncCopies {
        resource_id: resource_id.clone(),
        target_ids: vec![fixture.cursor_target()?],
    })?;

    assert_eq!(fixture.library_text()?, EDITED_SKILL, "the head stays");
    let mut store = LibraryStore::open(fixture.library.path())?;
    assert_eq!(
        store.resource_head(&resource_id)?,
        Some(head_before.clone()),
        "head revision does not move"
    );
    assert_eq!(
        store.resource_revisions(resource_id.as_str(), 10)?.len(),
        published_before,
        "no extra published or Restored revision"
    );
    let history = store.resource_revision_history(resource_id.as_str(), 10)?;
    let saved = history
        .iter()
        .filter(|revision| revision.is_saved_copy())
        .collect::<Vec<_>>();
    assert_eq!(saved.len(), 1, "one saved copy row: {history:?}");
    assert_eq!(saved[0].parents.as_slice(), &[head_before.revision_id]);
    assert_eq!(
        saved[0].origin(),
        Some(&RevisionOrigin::SavedFromHarness {
            harness: HarnessId::Cursor,
            path: "~/.cursor/skills/code-review".to_owned(),
        })
    );
    assert!(
        history
            .iter()
            .all(|revision| !matches!(revision.origin(), Some(RevisionOrigin::Restored { .. }))),
        "no Restored row: {history:?}"
    );
    assert!(
        store.revision_holds_file(
            &resource_id,
            &harnesses::fingerprint::sha256(USER_SKILL.as_bytes()),
        )?,
        "the copy is kept as a saved copy"
    );
    assert_eq!(fixture.copy_text(HarnessId::Cursor)?, EDITED_SKILL);
    assert_eq!(
        fixture
            .receipt(HarnessId::Cursor)?
            .map(|receipt| receipt.status),
        Some(InstallationStatus::InSync)
    );
    assert_eq!(
        fixture.detail()?.taken_copies,
        [] as [engine::read_models::TakenCopy; 0]
    );
    Ok(())
}

#[test]
fn taking_over_a_copy_changed_between_plan_and_read_overwrites_nothing()
-> Result<(), Box<dyn Error>> {
    const NEWER_COPY: &str =
        "---\nname: code-review\ndescription: Library review\n---\n\n# Edited during plan\n";
    let fixture = Delivered::both_edited_waiting()?;
    let resource_id = fixture.resource()?.id.clone();
    let target_ids = vec![fixture.cursor_target()?];
    let cursor_skill = fixture.cursor_copy().join("SKILL.md");
    let head_before = LibraryStore::open(fixture.library.path())?
        .resource_head(&resource_id)?
        .ok_or("head missing")?;

    let write_path = cursor_skill.clone();
    fixture
        .backend
        .on_copy_sync(CopySyncHookPoint::AfterPlan, move || {
            let _ = fs::write(&write_path, NEWER_COPY);
        });
    let raced = fixture.coordinator.mutate(LibraryMutation::SyncCopies {
        resource_id: resource_id.clone(),
        target_ids: target_ids.clone(),
    });
    assert_backend_refused(&raced, |error| {
        index_conflict(error, "the copy changed before it could be saved")
    });
    assert_eq!(
        fs::read_to_string(&cursor_skill)?,
        NEWER_COPY,
        "unsaved bytes are never overwritten"
    );
    let mut store = LibraryStore::open(fixture.library.path())?;
    assert_eq!(store.resource_head(&resource_id)?, Some(head_before));
    assert_eq!(
        store
            .resource_revision_history(resource_id.as_str(), 10)?
            .into_iter()
            .filter(domain::revision::ResourceRevision::is_saved_copy)
            .count(),
        0,
        "nothing saved when fingerprint mismatched"
    );
    drop(store);

    fixture.mutate(LibraryMutation::SyncCopies {
        resource_id: resource_id.clone(),
        target_ids,
    })?;
    assert_eq!(fixture.copy_text(HarnessId::Cursor)?, EDITED_SKILL);
    let mut store = LibraryStore::open(fixture.library.path())?;
    assert!(store.revision_holds_file(
        &resource_id,
        &harnesses::fingerprint::sha256(NEWER_COPY.as_bytes()),
    )?);
    assert_eq!(
        store
            .resource_revision_history(resource_id.as_str(), 10)?
            .into_iter()
            .filter(domain::revision::ResourceRevision::is_saved_copy)
            .count(),
        1
    );
    Ok(())
}

#[test]
fn taking_over_a_copy_changed_between_read_and_install_overwrites_nothing()
-> Result<(), Box<dyn Error>> {
    const NEWER_COPY: &str =
        "---\nname: code-review\ndescription: Library review\n---\n\n# Edited after backup\n";
    let fixture = Delivered::both_edited_waiting()?;
    let resource_id = fixture.resource()?.id.clone();
    let target_ids = vec![fixture.cursor_target()?];
    let cursor_skill = fixture.cursor_copy().join("SKILL.md");
    let head_before = LibraryStore::open(fixture.library.path())?
        .resource_head(&resource_id)?
        .ok_or("head missing")?;

    let write_path = cursor_skill.clone();
    fixture
        .backend
        .on_copy_sync(CopySyncHookPoint::AfterSave, move || {
            let _ = fs::write(&write_path, NEWER_COPY);
        });
    let raced = fixture.coordinator.mutate(LibraryMutation::SyncCopies {
        resource_id: resource_id.clone(),
        target_ids: target_ids.clone(),
    });
    assert_backend_refused(&raced, |error| target_changed(error, "code-review"));
    assert_eq!(
        fs::read_to_string(&cursor_skill)?,
        NEWER_COPY,
        "newer unsaved bytes are never overwritten"
    );
    let store = LibraryStore::open(fixture.library.path())?;
    assert_eq!(
        store.resource_head(&resource_id)?,
        Some(head_before.clone())
    );
    assert!(
        store.revision_holds_file(
            &resource_id,
            &harnesses::fingerprint::sha256(USER_SKILL.as_bytes()),
        )?,
        "original bytes were safely backed up"
    );
    drop(store);

    fixture.mutate(LibraryMutation::SyncCopies {
        resource_id: resource_id.clone(),
        target_ids,
    })?;
    assert_eq!(fixture.copy_text(HarnessId::Cursor)?, EDITED_SKILL);
    let mut store = LibraryStore::open(fixture.library.path())?;
    assert_eq!(store.resource_head(&resource_id)?, Some(head_before));
    assert!(store.revision_holds_file(
        &resource_id,
        &harnesses::fingerprint::sha256(NEWER_COPY.as_bytes()),
    )?);
    assert_eq!(
        store
            .resource_revision_history(resource_id.as_str(), 10)?
            .into_iter()
            .filter(domain::revision::ResourceRevision::is_saved_copy)
            .count(),
        2,
        "both distinct copies are kept in Version history"
    );
    Ok(())
}

#[test]
fn interrupted_take_over_after_backup_retries_without_duplicating_saved_copy()
-> Result<(), Box<dyn Error>> {
    let fixture = Delivered::both_edited_waiting()?;
    let resource_id = fixture.resource()?.id.clone();
    let target_ids = vec![fixture.cursor_target()?];
    let mut store = LibraryStore::open(fixture.library.path())?;
    let head_before = store
        .resource_head(&resource_id)?
        .ok_or("head missing before take over")?;
    let published_before = store.resource_revisions(resource_id.as_str(), 10)?.len();
    drop(store);

    fixture.backend.inject_failure(FailurePoint::Applying);
    let interrupted = fixture.coordinator.mutate(LibraryMutation::SyncCopies {
        resource_id: resource_id.clone(),
        target_ids: target_ids.clone(),
    });
    assert_backend_refused(&interrupted, |error| {
        injected(error, FailurePoint::Applying)
    });
    assert_eq!(
        fixture.library_text()?,
        EDITED_SKILL,
        "head never moved to the harness copy"
    );
    assert_eq!(
        fixture.copy_text(HarnessId::Cursor)?,
        USER_SKILL,
        "harness copy was untouched by interrupted install"
    );
    let mut store = LibraryStore::open(fixture.library.path())?;
    assert_eq!(
        store.resource_head(&resource_id)?,
        Some(head_before.clone())
    );
    assert_eq!(
        store
            .resource_revision_history(resource_id.as_str(), 10)?
            .into_iter()
            .filter(domain::revision::ResourceRevision::is_saved_copy)
            .count(),
        1,
        "backup committed before interruption"
    );
    drop(store);

    fixture.mutate(LibraryMutation::SyncCopies {
        resource_id: resource_id.clone(),
        target_ids,
    })?;
    assert_eq!(fixture.copy_text(HarnessId::Cursor)?, EDITED_SKILL);
    assert_eq!(
        fixture
            .receipt(HarnessId::Cursor)?
            .map(|receipt| receipt.status),
        Some(InstallationStatus::InSync)
    );
    assert_eq!(
        fixture.detail()?.taken_copies,
        [] as [engine::read_models::TakenCopy; 0]
    );
    let mut store = LibraryStore::open(fixture.library.path())?;
    assert_eq!(store.resource_head(&resource_id)?, Some(head_before));
    assert_eq!(
        store.resource_revisions(resource_id.as_str(), 10)?.len(),
        published_before,
        "no Restored row"
    );
    let history = store.resource_revision_history(resource_id.as_str(), 10)?;
    assert_eq!(
        history
            .iter()
            .filter(|revision| revision.is_saved_copy())
            .count(),
        1,
        "retry did not duplicate the saved copy: {history:?}"
    );
    assert!(
        history
            .iter()
            .all(|revision| !matches!(revision.origin(), Some(RevisionOrigin::Restored { .. })))
    );
    Ok(())
}

#[test]
fn keeping_theirs_forgets_the_edited_copys_receipt() -> Result<(), Box<dyn Error>> {
    let fixture = Delivered::both_edited_waiting()?;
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
    assert_eq!(
        fixture.detail()?.taken_copies,
        [] as [engine::read_models::TakenCopy; 0]
    );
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

const AGENTS_COPY: &str = ".agents/skills/code-review";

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
    // The temporary home resolves through a link on some systems, so the recorded path is
    // compared rather than spelled out.
    assert!(
        matches!(origins[0], Some(RevisionOrigin::AdoptedFromSource { .. })),
        "{origins:?}"
    );
    assert_eq!(origins[0], origins[1]);
    fixture.assert_sources_hold_the_head(AGENTS_COPY)?;
    assert_eq!(
        fixture.detail()?.taken_copies,
        [] as [engine::read_models::TakenCopy; 0]
    );

    assert!(fixture.deliver()? > 0);
    assert_eq!(fixture.copy_text(HarnessId::ClaudeCode)?, EDITED_SKILL);
    assert_eq!(
        fs::read_to_string(fixture.home_copy(AGENTS_COPY).join("SKILL.md"))?,
        EDITED_SKILL
    );
    assert_eq!(fixture.observe()?.attention_count, 0);
    assert_eq!(
        fixture.detail()?.taken_copies,
        [] as [engine::read_models::TakenCopy; 0]
    );
    Ok(())
}

const ORCA_COPY: &str = ".agents/skills/orca-computer-use";
const ORCA_VERSIONS: [&str; 3] = [
    "---\nname: orca-computer-use\ndescription: Use the computer through Orca\n---\n\n# Orca computer use\n\nVersion 1.\n",
    "---\nname: orca-computer-use\ndescription: Use the computer through Orca\n---\n\n# Orca computer use\n\nVersion 2.\n",
    "---\nname: orca-computer-use\ndescription: Use the computer through Orca\n---\n\n# Orca computer use\n\nVersion 3.\n",
];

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
        assert_eq!(
            fixture.detail()?.taken_copies,
            [] as [engine::read_models::TakenCopy; 0]
        );
    }
    Ok(())
}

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

#[cfg(unix)]
#[test]
fn an_edit_adding_a_script_to_a_tracked_copy_is_saved_and_overwritten() -> Result<(), Box<dyn Error>>
{
    use std::os::unix::fs::PermissionsExt as _;

    let fixture = Delivered::adopted(AGENTS_COPY, LIBRARY_SKILL)?;
    let resource_id = fixture.resource()?.id.clone();
    let script = fixture.home_copy(AGENTS_COPY).join("scripts/review.sh");
    fs::create_dir_all(script.parent().ok_or("no scripts folder")?)?;
    fs::write(&script, "#!/bin/sh\necho review\n")?;
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755))?;
    fixture.observe()?;

    assert_eq!(fixture.library_text()?, LIBRARY_SKILL, "nothing adopted");
    assert_eq!(fixture.resource()?.files.len(), 1);
    assert!(!script.exists(), "tracked copy overwritten with head");
    let mut store = LibraryStore::open(fixture.library.path())?;
    let saved = store
        .resource_revision_history(resource_id.as_str(), 10)?
        .into_iter()
        .filter(domain::revision::ResourceRevision::is_saved_copy)
        .collect::<Vec<_>>();
    assert_eq!(saved.len(), 1, "script-bearing edit kept as saved copy");
    assert!(
        saved[0]
            .files
            .iter()
            .any(|file| file.relative_path == "scripts/review.sh"),
        "{:?}",
        saved[0].files
    );
    assert!(fixture.detail()?.taken_copies.is_empty());
    Ok(())
}

#[test]
fn a_tracked_and_a_delivered_copy_edited_differently_are_both_saved_and_overwritten()
-> Result<(), Box<dyn Error>> {
    let fixture = Delivered::adopted(AGENTS_COPY, LIBRARY_SKILL)?;
    let resource_id = fixture.resource()?.id.clone();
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
    fixture.observe_after_quiet()?;

    assert_eq!(fixture.library_text()?, LIBRARY_SKILL, "head unchanged");
    assert_eq!(
        fixture
            .receipt(HarnessId::ClaudeCode)?
            .map(|receipt| receipt.status),
        Some(InstallationStatus::InSync)
    );
    assert_eq!(fixture.copy_text(HarnessId::ClaudeCode)?, LIBRARY_SKILL);
    assert_eq!(
        fs::read_to_string(fixture.home_copy(AGENTS_COPY).join("SKILL.md"))?,
        LIBRARY_SKILL
    );
    let mut store = LibraryStore::open(fixture.library.path())?;
    let saved = store
        .resource_revision_history(resource_id.as_str(), 10)?
        .into_iter()
        .filter(domain::revision::ResourceRevision::is_saved_copy)
        .collect::<Vec<_>>();
    assert_eq!(saved.len(), 2, "both differing copies saved: {saved:?}");
    assert!(store.revision_holds_file(
        &resource_id,
        &harnesses::fingerprint::sha256(USER_SKILL.as_bytes()),
    )?);
    assert!(store.revision_holds_file(
        &resource_id,
        &harnesses::fingerprint::sha256(EDITED_SKILL.as_bytes()),
    )?);
    assert!(fixture.detail()?.taken_copies.is_empty());
    Ok(())
}

#[test]
fn fight_guard_stops_automatic_overwrites_after_three_per_hour() -> Result<(), Box<dyn Error>> {
    let fixture = Delivered::new()?;
    fixture.agent_writes.store(false, Ordering::SeqCst);

    for round in 1..=crate::sync_guard::MAX_AUTOMATIC_OVERWRITES_PER_HOUR {
        let edit = format!(
            "---\nname: code-review\ndescription: Library review\n---\n\n# External edit {round}\n"
        );
        fixture.edit_copy(HarnessId::Cursor, &edit)?;
        fixture.observe_after_quiet()?;
        assert_eq!(
            fixture.copy_text(HarnessId::Cursor)?,
            LIBRARY_SKILL,
            "overwrite {round} succeeds"
        );
        assert!(fixture.detail()?.taken_copies.is_empty());
    }

    let fourth = &skill_md("code-review", "Library review", "External edit 4");
    fixture.edit_copy(HarnessId::Cursor, fourth)?;
    fixture.observe_after_quiet()?;
    assert_eq!(
        fixture.copy_text(HarnessId::Cursor)?,
        *fourth,
        "4th overwrite is blocked by the fight guard"
    );
    assert_eq!(
        fixture.status(HarnessId::Cursor)?,
        Some(InstallationStatus::Modified)
    );
    assert_eq!(
        fixture.question(HarnessId::Cursor)?,
        TakenCopyReason::CouldntUpdate("Cursor keeps changing its copy".to_owned())
    );

    fixture.wait(crate::sync_guard::SYNC_GUARD_WINDOW.as_secs());
    fixture.observe()?;
    assert_eq!(
        fixture.copy_text(HarnessId::Cursor)?,
        LIBRARY_SKILL,
        "sync resumes after the hour window expires"
    );
    assert!(fixture.detail()?.taken_copies.is_empty());
    Ok(())
}

#[test]
fn repeated_sync_of_same_differing_bytes_does_not_duplicate_saved_copy()
-> Result<(), Box<dyn Error>> {
    let fixture = Delivered::new()?;
    let resource_id = fixture.resource()?.id.clone();
    fixture.agent_writes.store(false, Ordering::SeqCst);

    for _ in 0..2 {
        fixture.edit_copy(HarnessId::Cursor, EDITED_SKILL)?;
        fixture.observe_after_quiet()?;
        assert_eq!(fixture.copy_text(HarnessId::Cursor)?, LIBRARY_SKILL);
    }

    let mut store = LibraryStore::open(fixture.library.path())?;
    let saved = store
        .resource_revision_history(resource_id.as_str(), 10)?
        .into_iter()
        .filter(domain::revision::ResourceRevision::is_saved_copy)
        .collect::<Vec<_>>();
    assert_eq!(
        saved.len(),
        1,
        "identical differing bytes produce only one saved copy across passes: {saved:?}"
    );
    Ok(())
}

fn seed_shared_fix_lint_receipts(
    library: &Path,
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
) -> Result<
    (
        ResourceId,
        ResourceId,
        domain::identifiers::TargetId,
        PathBuf,
    ),
    Box<dyn Error>,
> {
    let snapshot = LibraryStore::open(library)?.authoritative_snapshot()?;
    let skill = snapshot
        .resources
        .iter()
        .find(|resource| resource.kind == ResourceKind::Skill && resource.name == "fix-lint")
        .ok_or("missing fix-lint skill")?
        .clone();
    let command = snapshot
        .resources
        .iter()
        .find(|resource| resource.kind == ResourceKind::Command && resource.name == "fix-lint")
        .ok_or("missing fix-lint command")?
        .clone();

    let CommandResult::Resource { detail, .. } =
        coordinator.execute(LibraryCommand::ReadResource {
            generation: coordinator.current_generation()?,
            resource_id: skill.id.clone(),
        })?
    else {
        return Err("expected skill detail".into());
    };
    let claude = user_target(&detail.targets, HarnessId::ClaudeCode)?;
    let CommandResult::TargetInstallPlan { plan, .. } =
        coordinator.execute(LibraryCommand::PrepareInstallPlan {
            generation: coordinator.current_generation()?,
            resource_id: skill.id.clone(),
            target_id: claude.id.to_string(),
            expected_target_root: claude
                .install_root(ResourceKind::Skill)
                .to_string_lossy()
                .into_owned(),
            precondition: detail.precondition(),
            targets: None,
        })?
    else {
        return Err("expected install plan".into());
    };
    coordinator.mutate(LibraryMutation::Install {
        plan: Box::new(plan.into_plan()),
    })?;

    let mut store = LibraryStore::open(library)?;
    let mut auth = store.authoritative_metadata_snapshot()?;
    let skill_receipt = auth
        .installation_receipts
        .iter()
        .find(|receipt| receipt.resource_id == skill.id && receipt.target_id == claude.id)
        .ok_or("missing skill receipt")?
        .clone();
    let mut command_receipt = skill_receipt.clone();
    command_receipt.id = domain::identifiers::InstallationId::try_new("inst-fix-lint-command")?;
    command_receipt.resource_id = command.id.clone();
    command_receipt.digest = command.bundle_digest.as_str().to_owned();
    for file in &mut command_receipt.files {
        file.digest = "0".repeat(64);
    }
    command_receipt.status = InstallationStatus::Modified;
    auth.installation_receipts.push(command_receipt);
    store.publish_authoritative_snapshot(&auth, "seed-shared-artifact-root")?;

    Ok((
        skill.id.clone(),
        command.id.clone(),
        claude.id,
        PathBuf::from(&skill_receipt.artifact_root).join("SKILL.md"),
    ))
}

#[test]
fn shared_artifact_root_with_another_resource_surfaces_name_in_use_instead_of_ping_ponging()
-> Result<(), Box<dyn Error>> {
    let library = tempdir()?;
    let home = tempdir()?;
    fs::create_dir_all(home.path().join(".claude/skills"))?;

    ResourceAuthoring::default().create_resource(
        library.path(),
        CreateResourceInput {
            name: "fix-lint".to_owned(),
            description: "Fix lint skill".to_owned(),
            kind: ResourceKind::Skill,
            content: "# Skill fix-lint\n".to_owned(),
            tags: Vec::new(),
            invocation_policy: domain::resource::InvocationPolicy::default(),
        },
    )?;
    ResourceAuthoring::default().create_resource(
        library.path(),
        CreateResourceInput {
            name: "fix-lint".to_owned(),
            description: "Fix lint command".to_owned(),
            kind: ResourceKind::Command,
            content: "# Command fix-lint\n".to_owned(),
            tags: Vec::new(),
            invocation_policy: domain::resource::InvocationPolicy::default(),
        },
    )?;

    let clock = Arc::new(AtomicU64::new(0));
    let agent_writes = Arc::new(AtomicBool::new(true));
    let backend = backend(library.path(), home.path(), &clock, &agent_writes);
    let coordinator = test_coordinator(backend);

    let observe = |clock_step: u64| -> Result<(), Box<dyn Error>> {
        clock.fetch_add(clock_step, Ordering::SeqCst);
        let generation = coordinator.current_generation()?;
        coordinator.execute(LibraryCommand::ObserveSources {
            generation,
            request: SourceRefreshRequest::full_scan(),
        })?;
        Ok(())
    };
    observe(0)?;

    let (skill_id, command_id, claude_id, skill_file) =
        seed_shared_fix_lint_receipts(library.path(), &coordinator)?;
    let original_bytes = fs::read_to_string(&skill_file)?;
    assert!(original_bytes.contains("# Skill fix-lint"));

    for writes in [true, false, true] {
        agent_writes.store(writes, Ordering::SeqCst);
        observe(0)?;
        observe(EDIT_QUIET_PERIOD.as_secs() + 1)?;
        assert_eq!(
            fs::read_to_string(&skill_file)?,
            original_bytes,
            "shared artifact_root must never ping-pong or overwrite the other Resource"
        );
    }

    let CommandResult::Resource {
        detail: command_detail,
        ..
    } = coordinator.execute(LibraryCommand::ReadResourceReview {
        generation: coordinator.current_generation()?,
        resource_id: command_id.clone(),
    })?
    else {
        return Err("expected command review detail".into());
    };
    assert!(
        command_detail.taken_copies.iter().any(|copy| matches!(
            &copy.reason,
            TakenCopyReason::NameInUse(other)
                if other.resource_id == skill_id && other.kind == ResourceKind::Skill
        )),
        "expected NameInUse naming fix-lint skill, got: {:?}",
        command_detail.taken_copies
    );
    assert!(command_detail.recent_saved_copies.is_empty());

    let sync_result = coordinator.mutate(LibraryMutation::SyncCopies {
        resource_id: command_id,
        target_ids: vec![claude_id.to_string()],
    });
    assert!(
        sync_result
            .err()
            .is_some_and(|error| error.to_string().contains("already uses this name")),
        "SyncCopies must refuse shared artifact_root"
    );
    Ok(())
}

#[test]
fn a_damaged_resource_still_opens_and_its_files_can_be_restored() -> Result<(), Box<dyn Error>> {
    let delivered = Delivered::new()?;
    let resource = delivered.resource()?;
    let before = delivered.detail()?;
    assert_eq!(before.shown_files, ShownFiles::Own);
    let entrypoint = delivered
        .library
        .path()
        .join("resources")
        .join(&resource.id)
        .join("canonical")
        .join("SKILL.md");
    assert_eq!(fs::read_to_string(&entrypoint)?, LIBRARY_SKILL);
    fs::write(&entrypoint, "changed by another program")?;

    let damaged = delivered.coordinator.review(&resource.id)?;

    assert_eq!(damaged.shown_files, ShownFiles::SavedCopy);
    assert_eq!(
        damaged.resource.entrypoint_content,
        before.resource.entrypoint_content
    );
    assert_eq!(damaged.head_revision_id, before.head_revision_id);
    // Nothing is delivered from it, and looking changes nothing.
    let Err(refusal) = current_precondition(&delivered.coordinator, &resource.id) else {
        return Err("an ordinary read took the damaged files".into());
    };
    assert!(
        refusal.to_string().contains("canonical file size mismatch"),
        "{refusal}"
    );
    assert_eq!(
        fs::read_to_string(&entrypoint)?,
        "changed by another program"
    );

    delivered.mutate(LibraryMutation::RestoreRevision {
        resource_id: resource.id.clone(),
        revision_id: damaged.head_revision_id.clone(),
        expected_head_revision_id: damaged.head_revision_id,
    })?;

    assert_eq!(fs::read_to_string(&entrypoint)?, LIBRARY_SKILL);
    assert_eq!(delivered.detail()?.shown_files, ShownFiles::Own);
    Ok(())
}

const OWN_HEADING: &str = "# My way to review\n\nRead it.\n";

/// [`OWN_HEADING`] as an earlier Kitling delivered it, with the name as another heading.
fn delivered_with_an_added_heading() -> Result<Delivered, Box<dyn Error>> {
    let fixture = Delivered::with_resource(|library| {
        ResourceAuthoring::default()
            .create_resource(library, skill_input("code-review", OWN_HEADING))?;
        Ok(())
    })?;
    let mut store = LibraryStore::open(fixture.library.path())?;
    let mut snapshot = store.authoritative_metadata_snapshot()?;
    for receipt in &mut snapshot.installation_receipts {
        for file in &mut receipt.files {
            if file.relative_path != "SKILL.md" {
                continue;
            }
            let delivered = fs::read_to_string(&file.absolute_path)?;
            if !delivered.contains("# code-review\n") {
                fs::write(
                    &file.absolute_path,
                    delivered.replace("# My way", "# code-review\n\n# My way"),
                )?;
            }
            file.digest = harnesses::fingerprint::sha256(fs::read(&file.absolute_path)?);
        }
        receipt.digest = harnesses::fingerprint::target_fingerprint(
            &receipt
                .files
                .iter()
                .map(|file| harnesses::fingerprint::TargetArtifactEntry {
                    path: file.absolute_path.clone(),
                    digest: file.digest.clone(),
                    executable: file.executable,
                    kind: harnesses::fingerprint::TargetEntryKind::File,
                    size: 0,
                })
                .collect::<Vec<_>>(),
        );
    }
    store.publish_authoritative_snapshot(&snapshot, "an-earlier-kitling")?;
    drop(store);
    Ok(fixture)
}

#[test]
fn an_edit_to_a_copy_with_an_added_heading_leaves_that_heading_out() -> Result<(), Box<dyn Error>> {
    let fixture = delivered_with_an_added_heading()?;
    let versions = fixture.version_count()?;
    fixture.observe_after_quiet()?;
    assert_eq!(fixture.version_count()?, versions, "nothing was edited");

    let old = fixture.copy_text(HarnessId::ClaudeCode)?;
    assert!(old.contains("# code-review\n\n# My way"), "{old}");
    fixture.edit_copy(
        HarnessId::ClaudeCode,
        &old.replace("Read it.", "Read it twice."),
    )?;
    fixture.observe_after_quiet()?;
    assert_eq!(
        fixture.library_text()?.trim(),
        "# My way to review\n\nRead it twice."
    );
    assert_eq!(fixture.version_count()?, versions + 1);
    Ok(())
}

#[test]
fn an_edit_over_kitlings_own_bytes_is_kept_before_it_is_written_over() -> Result<(), Box<dyn Error>>
{
    let fixture = delivered_with_an_added_heading()?;
    let resource_id = fixture.resource()?.id.clone();
    let target_id = fixture
        .receipt(HarnessId::ClaudeCode)?
        .ok_or("no receipt")?
        .target_id
        .to_string();
    let mut store = LibraryStore::open(fixture.library.path())?;
    let mut snapshot = store.authoritative_metadata_snapshot()?;
    snapshot.installation_receipts.clear();
    store.publish_authoritative_snapshot(&snapshot, "receipts-lost")?;
    drop(store);
    // The automatic pass takes in the copy it finds, then settles it.
    let (_, found) = fixture.coordinator.observe_sources()?;
    fixture.mutate(LibraryMutation::AdoptNativeResources {
        candidates: found
            .candidates
            .into_iter()
            .map(|candidate| candidate.candidate)
            .collect(),
    })?;
    let copy = fixture.home_copy(".claude/skills/code-review/SKILL.md");
    let edited = fs::read_to_string(&copy)?.replace("Read it.", "Read it twice.");
    let raced = Arc::new(AtomicBool::new(false));
    fixture
        .backend
        .on_copy_sync(CopySyncHookPoint::BeforePlan, {
            let (copy, edited, raced) = (copy, edited.clone(), Arc::clone(&raced));
            move || raced.store(fs::write(&copy, &edited).is_ok(), Ordering::SeqCst)
        });
    fixture.mutate(LibraryMutation::SyncCopies {
        resource_id: resource_id.clone(),
        target_ids: vec![target_id],
    })?;

    assert!(raced.load(Ordering::SeqCst), "the copy was taken over");
    assert!(
        LibraryStore::open(fixture.library.path())?.revision_holds_file(
            &resource_id,
            &harnesses::fingerprint::sha256(edited.as_bytes()),
        )?,
        "the edit is in Version history"
    );
    Ok(())
}

/// Edits the found copy and Claude Code's by turns, `apart` seconds after each other, and returns
/// how many edits were taken in.
fn edits_by_turns(fixture: &Delivered, rounds: usize, apart: u64) -> Result<usize, Box<dyn Error>> {
    let copies = [
        fixture.home_copy(AGENTS_COPY),
        fixture.copy(HarnessId::ClaudeCode)?,
    ]
    .map(|copy| copy.join("SKILL.md"));
    assert!(!fs::symlink_metadata(copies[1].parent().ok_or("no folder")?)?.is_symlink());
    let mut taken = 0;
    for round in 0..rounds {
        let edited = LIBRARY_SKILL.trim_end().to_owned() + &format!("\n\nRound {round}.\n");
        fs::write(&copies[round % 2], &edited)?;
        fixture.wait(apart);
        fixture.observe_after_quiet()?;
        fixture.deliver()?;
        taken += usize::from(fixture.library_text()? == edited);
    }
    Ok(taken)
}

#[test]
fn edits_by_turns_at_a_persons_pace_are_all_taken_in() -> Result<(), Box<dyn Error>> {
    let fixture = Delivered::adopted(AGENTS_COPY, LIBRARY_SKILL)?;
    assert_eq!(edits_by_turns(&fixture, 12, 120)?, 12);
    Ok(())
}

#[test]
fn an_edit_held_back_from_an_exchange_is_taken_in_once_it_is_over() -> Result<(), Box<dyn Error>> {
    let fixture = Delivered::adopted(AGENTS_COPY, LIBRARY_SKILL)?;
    let start = fixture.version_count()?;
    let found = fixture.home_copy(AGENTS_COPY).join("SKILL.md");
    let claude = fixture.copy(HarnessId::ClaudeCode)?.join("SKILL.md");
    let edited =
        |round: usize| LIBRARY_SKILL.trim_end().to_owned() + &format!("\n\nAnswer {round}.\n");
    // The first edit answers nothing; the seventh after it is the found copy's.
    for round in 0..8 {
        let path = if round % 2 == 0 { &claude } else { &found };
        fs::write(path, edited(round))?;
        fixture.observe_after_quiet()?;
        fixture.deliver()?;
    }
    assert_eq!(
        fixture.library_text()?,
        edited(6),
        "six answers are taken in"
    );
    assert_eq!(fixture.version_count()?, start + 7);
    assert_eq!(fs::read_to_string(&found)?, edited(7), "the seventh stays");
    let claims = fixture.detail()?.taken_copies;
    assert!(!claims.is_empty(), "and is said to wait");

    fixture.wait(3_600);
    fixture.observe_after_quiet()?;
    fixture.deliver()?;
    assert_eq!(fixture.library_text()?, edited(7));
    assert_eq!(fs::read_to_string(&claude)?, edited(7));
    assert_eq!(fs::read_to_string(&found)?, edited(7));
    Ok(())
}
