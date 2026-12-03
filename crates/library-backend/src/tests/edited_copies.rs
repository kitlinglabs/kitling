//! A copy Kitling delivered or adopted that someone edited in its harness. An edit to a copy
//! Kitling delivered is taken in once it has been quiet for the quiet period, as the version
//! "Edited in <harness>", and reaches every other Target; the cases that ask list the copy as
//! the user's own with the question. An edit to a tracked copy that held the head is adopted on
//! the next observation; any other edit is listed as the user's own copy, for them to choose
//! Use the copy's version, Use Kitling's version, or Keep theirs.

use super::*;
use crate::edit_flow::{EDIT_QUIET_PERIOD, EditFlow};
use domain::installation::{InstallationReceipt, InstallationStatus};
use domain::revision::RevisionOrigin;
use engine::read_models::{LibraryStatusReadModel, ResourceDetail, SettlingEdits, TakenCopyReason};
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

/// A Library `code-review` Skill, created in Kitling (which the model may run, so every harness
/// receives its files verbatim) or adopted from a person's copy ([`Self::adopted`]), delivered
/// automatically to every harness the home has. Its clock only moves when a test says so.
struct Delivered {
    library: tempfile::TempDir,
    home: tempfile::TempDir,
    backend: SqliteLibraryBackend,
    coordinator: LibraryCoordinator<SqliteLibraryBackend>,
    /// Seconds on the edit flow's clock.
    clock: Arc<AtomicU64>,
    /// Whether agents may change the Library (Settings › Agent access).
    agent_writes: Arc<AtomicBool>,
}

/// A backend over `library` for `home`, whose edit flow reads `clock` and `agent_writes`, and
/// whose Trash is the home's `Trash` folder.
fn backend(
    library: &Path,
    home: &Path,
    clock: &Arc<AtomicU64>,
    agent_writes: &Arc<AtomicBool>,
) -> SqliteLibraryBackend {
    let (clock, agent_writes) = (Arc::clone(clock), Arc::clone(agent_writes));
    SqliteLibraryBackend::new(library, HarnessEnvironment::for_home(home))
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

    /// A Library made by `create`, delivered to every harness the home has.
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
        let coordinator = LibraryCoordinator::new(
            LibraryId::from_u128(1),
            backend.clone(),
            CoordinatorConfig::default(),
        );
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
        let clock = Arc::new(AtomicU64::new(0));
        let agent_writes = Arc::new(AtomicBool::new(true));
        let backend = backend(library.path(), home.path(), &clock, &agent_writes);
        let coordinator = LibraryCoordinator::new(
            LibraryId::from_u128(1),
            backend.clone(),
            CoordinatorConfig::default(),
        );
        let fixture = Self {
            library,
            home,
            backend,
            coordinator,
            clock,
            agent_writes,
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
        assert_eq!(
            fixture.detail()?.taken_copies,
            [] as [engine::read_models::TakenCopy; 0]
        );
        Ok(fixture)
    }

    /// Observes every harness, as the desktop's full refresh does.
    fn observe(&self) -> Result<LibraryStatusReadModel, Box<dyn Error>> {
        Ok(self.observation()?.0)
    }

    /// Observes every harness; the status and the edits still settling.
    fn observation(
        &self,
    ) -> Result<(LibraryStatusReadModel, Option<SettlingEdits>), Box<dyn Error>> {
        let CommandResult::SourceRefresh {
            read_model, result, ..
        } = self.coordinator.execute(LibraryCommand::ObserveSources {
            generation: self.coordinator.current_generation()?,
            request: SourceRefreshRequest::full_scan(),
        })?
        else {
            return Err("source observation did not complete".into());
        };
        Ok((read_model, result.settling_edits))
    }

    /// Moves the edit flow's clock on by `seconds`.
    fn wait(&self, seconds: u64) {
        self.clock.fetch_add(seconds, Ordering::SeqCst);
    }

    /// Observes, lets the quiet period pass with nothing changing, and observes again, as the
    /// host's follow-up observation does.
    fn observe_after_quiet(&self) -> Result<LibraryStatusReadModel, Box<dyn Error>> {
        self.observe()?;
        self.wait(EDIT_QUIET_PERIOD.as_secs());
        self.observe()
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
        Ok(fs::read_to_string(self.copy(harness)?.join("SKILL.md"))?)
    }

    /// The folder of `harness`'s user copy, as its receipt names it.
    fn copy(&self, harness: HarnessId) -> Result<PathBuf, Box<dyn Error>> {
        Ok(PathBuf::from(
            self.receipt(harness)?.ok_or("no receipt")?.artifact_root,
        ))
    }

    /// Writes `content` as `harness`'s copy of the skill, as a person would.
    fn edit_copy(&self, harness: HarnessId, content: &str) -> Result<(), Box<dyn Error>> {
        fs::write(self.copy(harness)?.join("SKILL.md"), content)?;
        Ok(())
    }

    /// How many versions the Resource has.
    fn version_count(&self) -> Result<usize, Box<dyn Error>> {
        Ok(revision_origins(self.library.path(), self.resource()?.id.as_str())?.len())
    }

    fn status(&self, harness: HarnessId) -> Result<Option<InstallationStatus>, Box<dyn Error>> {
        Ok(self.receipt(harness)?.map(|receipt| receipt.status))
    }

    /// The question `harness`'s copy asks, from the detail the Resource page reads.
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
    /// delivery reached it; marks Cursor's receipt `Modified` without running the automatic-sync
    /// observation pass, for testing explicit `SyncCopies` / `ExcludeTarget`
    /// and race/crash hooks directly.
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

/// An edit to Kitling's copy waits for the quiet period, with nothing written and nothing
/// waiting for the user; then it becomes the head, "Edited in Claude Code", the copy's receipt
/// reads in sync, the Library's list says so, and automatic delivery takes the edit to every
/// other harness, after which nothing needs attention.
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
    assert_eq!(page.entries[0].waiting_edit, None);

    assert!(fixture.deliver()? > 0);
    for harness in [HarnessId::Codex, HarnessId::Cursor, HarnessId::ClaudeCode] {
        assert_eq!(fixture.copy_text(harness)?, EDITED_SKILL, "{harness:?}");
    }
    assert_eq!(fixture.observe()?.attention_count, 0);
    Ok(())
}

/// Saves made within the quiet period of each other make one version: each change starts the
/// period again, and only the last save is taken in.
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

/// Finder's `.DS_Store`, Python's `__pycache__/` and line endings changed in a copy are no
/// edit: nothing is taken in, nothing settles, and nothing waits for the user.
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

/// Permissions don't spread: a capability field an edit adds is taken in with the edit, but
/// arrives not allowed, so delivery leaves it out until the user allows it.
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

/// A script an edit adds is a file of the version like any other: scripts are delivered as they
/// are (no file is approved to run), so it reaches every harness with its mode.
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

/// A Codex prompt holds only the command's body. An edit to it is merged: the edited body is
/// taken, and the description the prompt can't hold is kept.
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
    let prompt = fixture.home.path().join(".codex/prompts/review-pr.md");
    let library = fixture.resource()?.entrypoint_content.clone();
    let delivered = fs::read_to_string(&prompt)?;
    assert!(
        !delivered.contains("description"),
        "library: {library:?}, codex: {delivered:?}"
    );
    fs::write(&prompt, "Review the pull request, then test it.\n")?;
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
            harness: HarnessId::Codex,
            ..
        })
    ));
    assert_eq!(
        fixture.detail()?.taken_copies,
        [] as [engine::read_models::TakenCopy; 0]
    );
    Ok(())
}

/// The Library moved on before the copy was edited, and both changed SKILL.md: after the quiet
/// period, Cursor's edit is saved in Version history without moving the head, Kitling's newer
/// version overwrites Cursor's copy, and `recent_saved_copies` records Cursor.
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
    let status = fixture.observe_after_quiet()?;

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
    assert_eq!(status.auto_sync_notice_count, 1);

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

/// A Skill only the person runs: Cursor's copy holds its invocation key, so it is never the
/// Library's file byte for byte. An edit to that older copy, while the Library has a newer
/// version changing SKILL.md, is saved in Library form as a saved copy and overwritten with the
/// newer head's render.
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

/// The Library changed SKILL.md and the copy added a file: the two merge file by file, and
/// nothing asks.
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

/// Two harnesses' copies edited differently (D3): after the quiet period, neither is adopted;
/// both edits are saved as separate saved copies in Version history, both harnesses are
/// overwritten with the head, and `recent_saved_copies` names both harnesses.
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
    assert_eq!(status.auto_sync_notice_count, 2);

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

/// A copy edited so it can't be read (its frontmatter never closes, D7) is left untouched as
/// `Modified`, creates no saved copy, is never moved to the Trash, and surfaces as `Unreadable`.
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
    assert!(
        fixture
            .coordinator
            .execute(LibraryCommand::Mutate {
                generation: fixture.coordinator.current_generation()?,
                mutation: LibraryMutation::SyncCopies {
                    resource_id: resource_id.clone(),
                    target_ids: vec![claude.target_id.to_string()],
                },
            })
            .is_err(),
        "unreadable copy is never overwritten or trashed"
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

/// Fixing an unreadable copy in place takes the fix in.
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

/// With agent writes off (D2), an edit in a harness folder is saved as a saved copy after the
/// quiet period and reverted to Kitling's head; the head never moves.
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
    assert_eq!(status.auto_sync_notice_count, 1);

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

/// A saved copy backed up while agent writes were off can be restored in one click via
/// `RestoreRevision`, clearing `recent_saved_copies` once the head moves.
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

/// Kitling's copy in a Project this Mac doesn't trust: an edit there asks, naming the Project,
/// and trusting the Project takes it in.
#[test]
#[allow(clippy::too_many_lines)]
fn an_edit_in_an_untrusted_project_asks_until_it_is_trusted() -> Result<(), Box<dyn Error>> {
    let fixture = Delivered::new()?;
    let project_root = fixture.home.path().join("comfy-app");
    fs::create_dir_all(project_root.join(".claude/skills"))?;
    let CommandResult::Mutation {
        outcome: MutationOutcome::Project { project_id, .. },
        ..
    } = fixture.coordinator.execute(LibraryCommand::Mutate {
        generation: fixture.coordinator.current_generation()?,
        mutation: LibraryMutation::AddProject {
            input: domain::inputs::AddProjectInput {
                name: "comfy-app".into(),
                path: project_root.display().to_string(),
            },
        },
    })?
    else {
        return Err("project add did not complete".into());
    };
    // Installed into the Project on purpose, as Add to project does.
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

/// Dismissing the one-time automatic-sync notice clears `auto_sync_notice_count` and prevents
/// later syncs from re-arming it.
#[test]
fn dismissing_the_auto_sync_notice_clears_and_silences_the_counter() -> Result<(), Box<dyn Error>> {
    let fixture = Delivered::both_edited_waiting()?;
    let resource_id = fixture.resource()?.id.clone();
    fixture.mutate(LibraryMutation::SyncCopies {
        resource_id,
        target_ids: vec![fixture.cursor_target()?],
    })?;
    assert_eq!(fixture.observe()?.auto_sync_notice_count, 1);

    fixture.mutate(LibraryMutation::DismissAutoSyncNotice)?;
    assert_eq!(fixture.observe()?.auto_sync_notice_count, 0);

    // Another differing edit saved later does not re-arm the dismissed one-time notice.
    fixture.agent_writes.store(false, Ordering::SeqCst);
    fixture.edit_copy(
        HarnessId::Cursor,
        "---\nname: code-review\ndescription: Library review\n---\n\n# Another edit\n",
    )?;
    let status = fixture.observe_after_quiet()?;
    assert_eq!(status.auto_sync_notice_count, 0);
    Ok(())
}

/// `SyncCopies`: the copy is saved as a saved copy without moving the head or adding
/// a `Restored` row, and the head is written over the copy, whose receipt then reads in sync.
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

/// Race safety (plan → read): if the harness copy changes between planning and reading, take-over
/// stops on the fingerprint mismatch without saving a mismatched revision or overwriting the
/// newer bytes; a subsequent retry saves the newer bytes and installs the head.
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
    let raced = fixture.coordinator.execute(LibraryCommand::Mutate {
        generation: fixture.coordinator.current_generation()?,
        mutation: LibraryMutation::SyncCopies {
            resource_id: resource_id.clone(),
            target_ids: target_ids.clone(),
        },
    });
    assert!(
        raced.is_err(),
        "fingerprint mismatch must stop take over: {raced:?}"
    );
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

    // Retry saves NEWER_COPY and installs Kitling's head.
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

/// Race safety (read/save → install): if the harness copy changes after its bytes are read and
/// backed up but before `Install` writes, `Install` re-validates the plan's fingerprint and
/// refuses without overwriting the unsaved bytes; retrying saves the newer bytes too and installs.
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
    let raced = fixture.coordinator.execute(LibraryCommand::Mutate {
        generation: fixture.coordinator.current_generation()?,
        mutation: LibraryMutation::SyncCopies {
            resource_id: resource_id.clone(),
            target_ids: target_ids.clone(),
        },
    });
    assert!(
        raced.is_err(),
        "Install must reject TargetChanged when disk changed after backup: {raced:?}"
    );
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

    // Next pass backs up NEWER_COPY too and installs Kitling's head.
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

/// Crash safety: if the saved copy commits and `Install` is interrupted before writing, the head
/// never moved and a retry installs Kitling's version without duplicating the saved copy.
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
    let interrupted = fixture.coordinator.execute(LibraryCommand::Mutate {
        generation: fixture.coordinator.current_generation()?,
        mutation: LibraryMutation::SyncCopies {
            resource_id: resource_id.clone(),
            target_ids: target_ids.clone(),
        },
    });
    assert!(
        interrupted.is_err(),
        "injected failure interrupts install: {interrupted:?}"
    );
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

    // Retry: deduplicates the already-saved copy and finishes the install.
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

/// Keep theirs: the copy's receipt is forgotten and its files stay; nothing needs attention, and
/// automatic delivery never writes there again.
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
        assert_eq!(
            fixture.detail()?.taken_copies,
            [] as [engine::read_models::TakenCopy; 0]
        );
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
/// is never adopted as the head; instead it is saved as a saved copy in Version history and
/// overwritten with the head.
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

/// A tracked copy and a delivered copy edited differently in one pass: neither becomes the head,
/// both edits are saved as saved copies in Version history, and both copies are overwritten with
/// Kitling's head.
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

/// Fight guard: allows at most 3 automatic overwrites per `(Resource, Target)` per hour; the 4th
/// leaves the Target alone with `CouldntUpdate("<Harness> keeps changing its copy")`, and once
/// the hour window passes, automatic sync resumes.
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

    // 4th rewrite within the same hour trips the fight guard: left alone with residual reason.
    let fourth = "---\nname: code-review\ndescription: Library review\n---\n\n# External edit 4\n";
    fixture.edit_copy(HarnessId::Cursor, fourth)?;
    fixture.observe_after_quiet()?;
    assert_eq!(
        fixture.copy_text(HarnessId::Cursor)?,
        fourth,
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

    // Once the 1-hour sliding window passes, automatic sync resumes.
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

/// Deduplication across passes: if a harness writes the same differing bytes again on a later
/// pass, automatic sync reverts the copy without creating a duplicate saved-copy revision or
/// double-counting the D1 sync notice.
#[test]
fn repeated_sync_of_same_differing_bytes_does_not_duplicate_saved_copy()
-> Result<(), Box<dyn Error>> {
    let fixture = Delivered::new()?;
    let resource_id = fixture.resource()?.id.clone();
    fixture.agent_writes.store(false, Ordering::SeqCst);

    for _ in 0..2 {
        fixture.edit_copy(HarnessId::Cursor, EDITED_SKILL)?;
        let status = fixture.observe_after_quiet()?;
        assert_eq!(fixture.copy_text(HarnessId::Cursor)?, LIBRARY_SKILL);
        assert_eq!(
            status.auto_sync_notice_count, 1,
            "deduplicated retry does not inflate D1 notice count"
        );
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

/// Seeds a Skill and Command both named `fix-lint`, delivers the Skill to Claude Code, and adds
/// a colliding `Modified` receipt for the Command at the exact same `artifact_root`.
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
    let claude = detail
        .targets
        .iter()
        .find(|target| target.harness == HarnessId::ClaudeCode && target.scope == Scope::User)
        .ok_or("missing Claude Code target")?
        .clone();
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
    coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::Install {
            plan: Box::new(plan.into_plan()),
        },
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

/// Regression test for shared `artifact_root` auto-sync ping-pong: when a Command and a Skill
/// share the exact same Claude Code plugin folder (`~/.claude/skills/kitling/skills/fix-lint`)
/// and one holds a `Modified` receipt there while the other holds an `InSync` receipt,
/// observation classifies the hold as `TakenCopyReason::NameInUse` rather than `AutoSync` —
/// stopping overwrite ping-pong and surfacing `Open` / `Keep theirs`.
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
    let coordinator = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        backend,
        CoordinatorConfig::default(),
    );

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

    // Run several observation passes past the quiet period (with agent writes on and off):
    // neither Resource overwrites the other, and no saved copies are created.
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

    // Command's detail classifies the colliding receipt as `NameInUse` naming the Skill.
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

    // Direct `SyncCopies` on the colliding target is refused rather than overwriting.
    let sync_result = coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::SyncCopies {
            resource_id: command_id,
            target_ids: vec![claude_id.to_string()],
        },
    });
    assert!(
        sync_result
            .err()
            .is_some_and(|error| error.to_string().contains("already uses this name")),
        "SyncCopies must refuse shared artifact_root"
    );
    Ok(())
}
