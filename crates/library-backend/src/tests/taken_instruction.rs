//! A global instruction file taken by content Kitling did not write for an Instruction (Rule 3
//! of `docs/instructions-scope-plan.md`): nothing is written automatically, the Resource detail
//! names the Target, Keep excludes it, and Replace writes it while the old content stays
//! recoverable.

use super::*;
use domain::revision::RevisionOrigin;

const USER_NOTES: &str = "# Global notes\n";
const CONVENTIONS: &str = "# Project Conventions\n";

struct Taken {
    library: tempfile::TempDir,
    home: tempfile::TempDir,
    backend: SqliteLibraryBackend,
    coordinator: LibraryCoordinator<SqliteLibraryBackend>,
    conventions: domain::resource::Resource,
    codex: HarnessTarget,
    claude: HarnessTarget,
}

impl Taken {
    fn claude_md(&self) -> std::path::PathBuf {
        self.home.path().join(".claude/CLAUDE.md")
    }

    fn detail(&self) -> Result<engine::read_models::ResourceDetail, Box<dyn Error>> {
        let CommandResult::Resource { detail, .. } =
            self.coordinator
                .execute(LibraryCommand::ReadResourceReview {
                    generation: self.coordinator.current_generation()?,
                    resource_id: self.conventions.id.clone(),
                })?
        else {
            return Err("Resource detail read did not complete".into());
        };
        Ok(*detail)
    }

    fn mutate(
        &self,
        mutation: LibraryMutation,
    ) -> Result<Result<CommandResult, CoordinatorError<SqliteLibraryBackendError>>, Box<dyn Error>>
    {
        Ok(self.coordinator.execute(LibraryCommand::Mutate {
            generation: self.coordinator.current_generation()?,
            mutation,
        }))
    }
}

/// "Project Conventions" is delivered to Codex (`~/.codex/AGENTS.md`); Claude Code's
/// `~/.claude/CLAUDE.md` already holds the user's own notes. When `adopt_user_file`, those
/// notes were adopted into the Library as their own Instruction first.
fn taken_fixture(adopt_user_file: bool) -> Result<Taken, Box<dyn Error>> {
    let library = tempdir()?;
    let home = tempdir()?;
    fs::create_dir_all(home.path().join(".codex"))?;
    fs::create_dir_all(home.path().join(".claude"))?;
    fs::write(home.path().join(".claude/CLAUDE.md"), USER_NOTES)?;
    let environment = HarnessEnvironment::for_home(home.path());
    let configuration = HarnessConfiguration::new(true, [HarnessId::Codex, HarnessId::ClaudeCode]);
    let conventions = ResourceAuthoring::default().create_resource(
        library.path(),
        CreateResourceInput {
            kind: ResourceKind::Instruction,
            ..skill_input("Project Conventions", CONVENTIONS)
        },
    )?;
    let mut snapshot = load_test_snapshot(library.path())?;
    apply_harness_inventory(&mut snapshot, &environment);
    let target = |harness| {
        snapshot
            .targets
            .iter()
            .find(|target| target.harness == harness && target.scope == Scope::User)
            .cloned()
            .ok_or("user target missing")
    };
    let codex = target(HarnessId::Codex)?;
    let claude = target(HarnessId::ClaudeCode)?;
    LibraryStore::open(library.path())?
        .publish_authoritative_snapshot(&snapshot, "taken-instruction-test")?;
    let backend = SqliteLibraryBackend::with_harness_configuration(
        library.path(),
        environment.clone(),
        configuration,
    );
    let coordinator = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        backend.clone(),
        CoordinatorConfig::default(),
    );
    if adopt_user_file {
        let scan = discover_native_resources(&environment, &[])?;
        assert_eq!(
            scan.candidates.len(),
            1,
            "only the user's CLAUDE.md is found"
        );
        coordinator.execute(LibraryCommand::Mutate {
            generation: coordinator.current_generation()?,
            mutation: LibraryMutation::AdoptNativeResources {
                candidates: scan.candidates.into_boxed_slice(),
            },
        })?;
    }
    let files = load_resource_files(library.path(), &conventions)?;
    let codex_plan = plan_install(&conventions, &files, &codex, None)?;
    coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::Install {
            plan: Box::new(codex_plan),
        },
    })?;
    Ok(Taken {
        library,
        home,
        backend,
        coordinator,
        conventions,
        codex,
        claude,
    })
}

/// The Claude Code Target's plan names the taken file, automatic delivery would not apply it,
/// and the detail shows the Target once; nothing is written.
#[test]
fn a_taken_global_instruction_file_is_named_in_the_detail_and_left_alone()
-> Result<(), Box<dyn Error>> {
    let taken = taken_fixture(true)?;
    let CommandResult::TargetInstallPlan { plan, .. } =
        taken
            .coordinator
            .execute(LibraryCommand::PrepareInstallPlan {
                generation: taken.coordinator.current_generation()?,
                resource_id: taken.conventions.id.clone(),
                target_id: taken.claude.id.to_string(),
                expected_target_root: taken
                    .claude
                    .install_root(ResourceKind::Instruction)
                    .to_string_lossy()
                    .into_owned(),
                precondition: current_precondition(&taken.coordinator, &taken.conventions.id)?,
                targets: None,
            })?
    else {
        return Err("Claude Code plan missing".into());
    };
    assert_eq!(
        plan.instruction_file_taken(&taken.conventions),
        Some(taken.claude_md().to_string_lossy().as_ref()),
    );
    assert!(!plan.needs_automatic_delivery(&taken.conventions));

    let detail = taken.detail()?;
    assert_eq!(
        detail.taken_instruction_files,
        vec![engine::read_models::TakenInstructionFile {
            target_id: taken.claude.id.to_string(),
            file_name: "CLAUDE.md".into(),
        }]
    );
    assert_eq!(fs::read_to_string(taken.claude_md())?, USER_NOTES);
    Ok(())
}

/// Keep excludes the Target for this Instruction, so the detail no longer names it, and the
/// user's file stays as it is.
#[test]
fn keep_excludes_the_taken_target() -> Result<(), Box<dyn Error>> {
    let taken = taken_fixture(true)?;
    taken.mutate(LibraryMutation::ExcludeTarget {
        resource_id: taken.conventions.id.clone(),
        target_id: taken.claude.id.to_string(),
    })??;
    let detail = taken.detail()?;
    assert_eq!(
        detail.excluded_target_ids,
        vec![taken.claude.id.to_string()]
    );
    assert_eq!(
        detail.taken_instruction_files,
        [] as [engine::read_models::TakenInstructionFile; 0]
    );
    assert_eq!(fs::read_to_string(taken.claude_md())?, USER_NOTES);
    Ok(())
}

/// Replace writes this Instruction to the taken file; the user's notes stay in the Library, in
/// the capsule of the source they were adopted from, the head does not move, and the detail no
/// longer names the Target.
#[test]
fn replace_writes_the_instruction_and_keeps_the_previous_content() -> Result<(), Box<dyn Error>> {
    let taken = taken_fixture(true)?;
    let head_before = LibraryStore::open(taken.library.path())?
        .resource_head(&taken.conventions.id)?
        .ok_or("head missing before replace")?;
    let result = taken.mutate(LibraryMutation::ReplaceInstructionFile {
        resource_id: taken.conventions.id.clone(),
        target_id: taken.claude.id.to_string(),
    })??;
    assert!(
        matches!(
            result,
            CommandResult::Mutation {
                outcome: MutationOutcome::Installed { .. },
                ..
            }
        ),
        "{result:?}"
    );
    assert_eq!(
        fs::read_to_string(taken.claude_md())?,
        fs::read_to_string(taken.home.path().join(".codex/AGENTS.md"))?,
        "Claude Code reads the same Instruction Codex does"
    );
    assert!(fs::read_to_string(taken.claude_md())?.starts_with(CONVENTIONS.trim_end()));
    let detail = taken.detail()?;
    assert_eq!(
        detail.taken_instruction_files,
        [] as [engine::read_models::TakenInstructionFile; 0]
    );
    assert!(
        detail
            .installation_receipts
            .iter()
            .any(|receipt| receipt.target_id == taken.claude.id)
    );
    let mut store = LibraryStore::open(taken.library.path())?;
    assert_eq!(
        store.resource_head(&taken.conventions.id)?,
        Some(head_before),
        "head revision does not move"
    );
    let history = store.resource_revision_history(taken.conventions.id.as_str(), 10)?;
    assert!(
        history
            .iter()
            .all(|revision| !matches!(revision.origin(), Some(RevisionOrigin::Restored { .. })))
    );
    let snapshot = load_test_snapshot(taken.library.path())?;
    let notes = snapshot
        .resources
        .iter()
        .find(|resource| resource.id != taken.conventions.id)
        .ok_or("the adopted notes are missing")?;
    // The Library keeps the user's file as the adopted Resource.
    assert_eq!(
        load_resource_files(taken.library.path(), notes)?.files()[0].content,
        USER_NOTES.as_bytes()
    );
    Ok(())
}

/// A taken file the Library has not kept yet is saved as a saved copy of this Instruction before
/// Replace overwrites it: Replace succeeds, the head stays unchanged with no `Restored` row, and
/// the user's original notes are recoverable in Version history.
#[test]
fn replace_backs_up_an_unadopted_file_as_a_saved_copy_and_replaces_it() -> Result<(), Box<dyn Error>>
{
    let taken = taken_fixture(false)?;
    assert_eq!(taken.detail()?.taken_instruction_files.len(), 1);
    let mut store = LibraryStore::open(taken.library.path())?;
    let head_before = store
        .resource_head(&taken.conventions.id)?
        .ok_or("head missing before replace")?;
    let published_before = store
        .resource_revisions(taken.conventions.id.as_str(), 10)?
        .len();
    drop(store);

    let result = taken.mutate(LibraryMutation::ReplaceInstructionFile {
        resource_id: taken.conventions.id.clone(),
        target_id: taken.claude.id.to_string(),
    })??;
    assert!(
        matches!(
            result,
            CommandResult::Mutation {
                outcome: MutationOutcome::Installed { .. },
                ..
            }
        ),
        "{result:?}"
    );
    assert_eq!(
        fs::read_to_string(taken.claude_md())?,
        fs::read_to_string(taken.home.path().join(".codex/AGENTS.md"))?,
        "Claude Code reads the same Instruction Codex does"
    );
    assert!(fs::read_to_string(taken.claude_md())?.starts_with(CONVENTIONS.trim_end()));
    assert_eq!(
        taken.detail()?.taken_instruction_files,
        [] as [engine::read_models::TakenInstructionFile; 0]
    );
    let mut store = LibraryStore::open(taken.library.path())?;
    assert_eq!(
        store.resource_head(&taken.conventions.id)?,
        Some(head_before.clone()),
        "head revision does not move"
    );
    assert_eq!(
        store
            .resource_revisions(taken.conventions.id.as_str(), 10)?
            .len(),
        published_before,
        "no Restored or extra published row"
    );
    let history = store.resource_revision_history(taken.conventions.id.as_str(), 10)?;
    let saved = history
        .iter()
        .filter(|revision| revision.is_saved_copy())
        .collect::<Vec<_>>();
    assert_eq!(saved.len(), 1, "one saved copy row: {history:?}");
    assert_eq!(saved[0].parents.as_slice(), &[head_before.revision_id]);
    assert!(
        matches!(
            saved[0].origin(),
            Some(RevisionOrigin::SavedFromHarness {
                harness: HarnessId::ClaudeCode,
                ..
            })
        ),
        "{:?}",
        saved[0].origin()
    );
    assert!(
        history
            .iter()
            .all(|revision| !matches!(revision.origin(), Some(RevisionOrigin::Restored { .. })))
    );
    assert!(
        store.revision_holds_file(
            &taken.conventions.id,
            &harnesses::fingerprint::sha256(USER_NOTES.as_bytes()),
        )?,
        "the user's notes are recoverable in this Instruction's revisions"
    );
    Ok(())
}

/// An unreadable taken instruction file (not UTF-8, so it cannot be saved into Version history)
/// is still refused without overwriting it.
#[test]
fn replace_refuses_an_unreadable_file_without_overwriting() -> Result<(), Box<dyn Error>> {
    let taken = taken_fixture(false)?;
    let raw_bytes = [0xff_u8, 0xfe, 0x00, 0x01];
    fs::write(taken.claude_md(), raw_bytes)?;
    let refused = taken.mutate(LibraryMutation::ReplaceInstructionFile {
        resource_id: taken.conventions.id.clone(),
        target_id: taken.claude.id.to_string(),
    })?;
    assert!(refused.is_err(), "{refused:?}");
    assert_eq!(fs::read(taken.claude_md())?, raw_bytes);
    let mut store = LibraryStore::open(taken.library.path())?;
    let saved = store
        .resource_revision_history(taken.conventions.id.as_str(), 10)?
        .into_iter()
        .filter(domain::revision::ResourceRevision::is_saved_copy)
        .count();
    assert_eq!(saved, 0);
    Ok(())
}

/// If an unadopted instruction file changes between backup and install, Replace stops without
/// overwriting the newer bytes; if an interrupted Replace is retried after backup, it installs
/// without duplicating the saved copy.
#[test]
fn replace_after_backup_is_race_and_crash_safe() -> Result<(), Box<dyn Error>> {
    // Race: file changes after backup is saved, before Install runs.
    let taken = taken_fixture(false)?;
    let claude_md = taken.claude_md();
    let newer = "# Edited mid-replace\n";
    taken
        .backend
        .on_copy_sync(CopySyncHookPoint::AfterSave, move || {
            let _ = fs::write(&claude_md, newer);
        });
    let raced = taken.mutate(LibraryMutation::ReplaceInstructionFile {
        resource_id: taken.conventions.id.clone(),
        target_id: taken.claude.id.to_string(),
    })?;
    assert!(raced.is_err(), "install must refuse changed file");
    assert_eq!(
        fs::read_to_string(taken.claude_md())?,
        newer,
        "unsaved bytes are never overwritten"
    );

    // Crash: backup commits, Install is interrupted before writing; retry succeeds with 1 saved copy.
    let taken = taken_fixture(false)?;
    let head_before = LibraryStore::open(taken.library.path())?
        .resource_head(&taken.conventions.id)?
        .ok_or("head missing")?;
    taken.backend.inject_failure(FailurePoint::Applying);
    let interrupted = taken.mutate(LibraryMutation::ReplaceInstructionFile {
        resource_id: taken.conventions.id.clone(),
        target_id: taken.claude.id.to_string(),
    })?;
    assert!(interrupted.is_err(), "injected failure interrupts install");
    assert_eq!(
        fs::read_to_string(taken.claude_md())?,
        USER_NOTES,
        "file untouched on interrupted install"
    );
    // Replace plan itself now accepts this Instruction's own recoverable revision.
    assert!(
        taken
            .backend
            .replace_instruction_plan(&taken.conventions.id, taken.claude.id.as_str())
            .is_ok()
    );
    taken.mutate(LibraryMutation::ReplaceInstructionFile {
        resource_id: taken.conventions.id.clone(),
        target_id: taken.claude.id.to_string(),
    })??;
    assert!(fs::read_to_string(taken.claude_md())?.starts_with(CONVENTIONS.trim_end()));
    let mut store = LibraryStore::open(taken.library.path())?;
    assert_eq!(
        store.resource_head(&taken.conventions.id)?,
        Some(head_before)
    );
    let saved = store
        .resource_revision_history(taken.conventions.id.as_str(), 10)?
        .into_iter()
        .filter(domain::revision::ResourceRevision::is_saved_copy)
        .count();
    assert_eq!(saved, 1, "retry does not duplicate the saved copy");
    Ok(())
}

/// Another Instruction's delivered copy is taken too. Replace writes over it (its content is
/// that Instruction's own, kept in the Library) and stops that Instruction delivering there, so
/// the two never write the file in turn.
#[test]
fn replace_over_another_instructions_copy_excludes_that_target_for_it() -> Result<(), Box<dyn Error>>
{
    let taken = taken_fixture(false)?;
    fs::remove_file(taken.claude_md())?;
    taken.mutate(LibraryMutation::CreateResource {
        input: CreateResourceInput {
            kind: ResourceKind::Instruction,
            ..skill_input("Other Instruction", "# Other\n")
        },
        project_id: None,
        idempotency_key: None,
    })??;
    let other = load_test_snapshot(taken.library.path())?
        .resources
        .into_iter()
        .find(|resource| resource.name == "Other Instruction")
        .ok_or("the other Instruction is missing")?;
    let files = load_resource_files(taken.library.path(), &other)?;
    let other_plan = plan_install(&other, &files, &taken.claude, None)?;
    taken.mutate(LibraryMutation::Install {
        plan: Box::new(other_plan),
    })??;
    let other_copy = fs::read_to_string(taken.claude_md())?;
    assert_eq!(taken.detail()?.taken_instruction_files.len(), 1);

    taken.mutate(LibraryMutation::ReplaceInstructionFile {
        resource_id: taken.conventions.id.clone(),
        target_id: taken.claude.id.to_string(),
    })??;
    assert_ne!(fs::read_to_string(taken.claude_md())?, other_copy);
    assert_eq!(
        taken.detail()?.taken_instruction_files,
        [] as [engine::read_models::TakenInstructionFile; 0]
    );
    let CommandResult::Resource { detail, .. } =
        taken.coordinator.execute(LibraryCommand::ReadResource {
            generation: taken.coordinator.current_generation()?,
            resource_id: other.id.clone(),
        })?
    else {
        return Err("Resource detail read did not complete".into());
    };
    assert_eq!(
        detail.excluded_target_ids,
        vec![taken.claude.id.to_string()]
    );
    assert_eq!(
        load_resource_files(taken.library.path(), &other)?.files()[0].content,
        b"# Other\n",
        "the replaced copy is the other Instruction's own, kept in the Library"
    );
    Ok(())
}

/// Automatic delivery's link plan still refuses the taken file: only Replace gives it up.
#[test]
fn automatic_linked_delivery_leaves_the_taken_file_alone() -> Result<(), Box<dyn Error>> {
    let taken = taken_fixture(true)?;
    let mut snapshot = load_test_snapshot(taken.library.path())?;
    let environment = HarnessEnvironment::for_home(taken.home.path());
    apply_harness_inventory(&mut snapshot, &environment);
    let owner_receipt = snapshot
        .installation_receipts
        .iter()
        .find(|receipt| receipt.target_id == taken.codex.id)
        .ok_or("the Codex copy is missing")?;
    let bundle = load_resource_files(taken.library.path(), &taken.conventions)?;
    let link = harnesses::linked_delivery::link_from_owner(
        &taken.conventions,
        &bundle,
        &taken.claude,
        &taken.codex,
        owner_receipt,
    )?;
    let refused = harnesses::linked_delivery::plan_linked_delivery(
        &taken.conventions,
        &bundle,
        &taken.claude,
        &environment,
        None,
        link,
    );
    assert!(
        matches!(
            refused,
            Err(harnesses::error::HarnessError::InstructionFileTaken { .. })
        ),
        "{refused:?}"
    );
    assert_eq!(taken.detail()?.taken_instruction_files.len(), 1);
    assert_eq!(fs::read_to_string(taken.claude_md())?, USER_NOTES);
    Ok(())
}

/// With the Codex copy delivered and in sync, Replace links Claude Code's `CLAUDE.md` to it, as
/// automatic delivery would on a free path, and the user's notes stay in the Library.
#[test]
fn replace_links_to_the_delivered_codex_copy() -> Result<(), Box<dyn Error>> {
    let taken = taken_fixture(true)?;
    taken.mutate(LibraryMutation::ReplaceInstructionFile {
        resource_id: taken.conventions.id.clone(),
        target_id: taken.claude.id.to_string(),
    })??;
    let codex_md = taken.home.path().join(".codex/AGENTS.md");
    assert!(
        fs::symlink_metadata(taken.claude_md())?
            .file_type()
            .is_symlink(),
        "CLAUDE.md is a link, not a copy"
    );
    assert_eq!(
        fs::canonicalize(taken.claude_md())?,
        fs::canonicalize(&codex_md)?
    );
    let detail = taken.detail()?;
    assert_eq!(
        detail.taken_instruction_files,
        [] as [engine::read_models::TakenInstructionFile; 0]
    );
    assert!(detail.installation_receipts.iter().any(|receipt| {
        receipt.target_id == taken.claude.id
            && receipt
                .linked_alias
                .as_ref()
                .is_some_and(|link| link.owner_target_id == taken.codex.id)
    }));
    let snapshot = load_test_snapshot(taken.library.path())?;
    let notes = snapshot
        .resources
        .iter()
        .find(|resource| resource.id != taken.conventions.id)
        .ok_or("the adopted notes are missing")?;
    // The Library keeps the user's file as the adopted Resource.
    assert_eq!(
        load_resource_files(taken.library.path(), notes)?.files()[0].content,
        USER_NOTES.as_bytes()
    );
    Ok(())
}

/// Every file under a folder with its bytes.
type FileContents = Vec<(std::path::PathBuf, Vec<u8>)>;

/// Every file under `root` with its bytes, so a test can show nothing there was written.
fn files_under(root: &std::path::Path) -> Result<FileContents, Box<dyn Error>> {
    let mut files = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            if fs::symlink_metadata(&path)?.is_dir() {
                pending.push(path);
            } else {
                files.push((path.clone(), fs::read(&path)?));
            }
        }
    }
    files.sort();
    Ok(files)
}

impl Taken {
    fn codex_override(&self) -> std::path::PathBuf {
        self.home.path().join(".codex/AGENTS.override.md")
    }
}

/// Codex reads a non-empty `AGENTS.override.md` instead of `AGENTS.md`, so the Instruction
/// delivered there names the Codex Target; the detail read writes nothing in `~/.codex`
/// (`docs/harness-copies-plan.md` section 1).
#[test]
fn a_non_empty_codex_override_is_named_in_the_detail() -> Result<(), Box<dyn Error>> {
    let taken = taken_fixture(false)?;
    fs::write(taken.codex_override(), "# Override\n")?;
    let codex_root = taken.home.path().join(".codex");
    let before = files_under(&codex_root)?;
    let detail = taken.detail()?;
    assert_eq!(
        detail.instruction_overrides,
        vec![engine::read_models::InstructionOverride {
            target_id: taken.codex.id.to_string(),
            file_name: "AGENTS.override.md".into(),
        }]
    );
    assert_eq!(
        files_under(&codex_root)?,
        before,
        "nothing in ~/.codex is written"
    );
    Ok(())
}

/// A missing, empty or blank override is not read by Codex, so nothing is named.
#[test]
fn a_missing_or_empty_codex_override_is_not_named() -> Result<(), Box<dyn Error>> {
    let taken = taken_fixture(false)?;
    assert_eq!(
        taken.detail()?.instruction_overrides,
        [] as [engine::read_models::InstructionOverride; 0]
    );
    for blank in ["", " \n\t\n"] {
        fs::write(taken.codex_override(), blank)?;
        assert!(
            taken.detail()?.instruction_overrides.is_empty(),
            "{blank:?}"
        );
        assert_eq!(fs::read_to_string(taken.codex_override())?, blank);
    }
    Ok(())
}

/// An Instruction no longer delivered to Codex is not shadowed there.
#[test]
fn a_codex_override_is_not_named_for_an_instruction_kept_out_of_codex() -> Result<(), Box<dyn Error>>
{
    let taken = taken_fixture(false)?;
    fs::write(taken.codex_override(), "# Override\n")?;
    taken.mutate(LibraryMutation::ExcludeTarget {
        resource_id: taken.conventions.id.clone(),
        target_id: taken.codex.id.to_string(),
    })??;
    assert_eq!(
        taken.detail()?.instruction_overrides,
        [] as [engine::read_models::InstructionOverride; 0]
    );
    Ok(())
}

/// How far an interrupted Replace got before the process died.
#[derive(Clone, Copy, Debug)]
enum ReplaceCrash {
    /// `CLAUDE.md` was moved to the plan's quarantine name; the link does not exist yet.
    BeforeLink,
    /// The link exists; the quarantined file was not deleted yet.
    BeforeQuarantineDeleted,
}

/// Leaves the Library as a process that died mid-Replace would: the `Install` ledger row is
/// open with the linked Replace plan, and the native files are as `crash` says.
fn interrupt_replace(
    taken: &Taken,
    crash: ReplaceCrash,
) -> Result<std::path::PathBuf, Box<dyn Error>> {
    let backend = SqliteLibraryBackend::with_harness_configuration(
        taken.library.path(),
        HarnessEnvironment::for_home(taken.home.path()),
        HarnessConfiguration::new(true, [HarnessId::Codex, HarnessId::ClaudeCode]),
    );
    let (plan, _) =
        backend.replace_instruction_plan(&taken.conventions.id, taken.claude.id.as_str())?;
    let link = plan.linked_alias.clone().ok_or("Replace does not link")?;
    let (kind, details) =
        super::super::mutations::mutation_ledger_details(&LibraryMutation::Install {
            plan: Box::new(plan.clone()),
        })?;
    let store = LibraryStore::open(taken.library.path())?;
    store.begin_operation("interrupted-replace", kind, 1, &details)?;
    store.update_operation("interrupted-replace", OperationLedgerState::Applying, None)?;
    drop(store);
    let quarantine = taken
        .home
        .path()
        .join(format!(".claude/.CLAUDE.md.kitling-{}.remove", plan.id));
    fs::rename(taken.claude_md(), &quarantine)?;
    if matches!(crash, ReplaceCrash::BeforeQuarantineDeleted) {
        std::os::unix::fs::symlink(&link.link_text, taken.claude_md())?;
    }
    Ok(quarantine)
}

/// Opens the Library again, as the next launch does, and runs its startup refresh.
fn reopen_and_refresh(taken: &Taken) -> Result<(), Box<dyn Error>> {
    let reopened = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        SqliteLibraryBackend::with_harness_configuration(
            taken.library.path(),
            HarnessEnvironment::for_home(taken.home.path()),
            HarnessConfiguration::new(true, [HarnessId::Codex, HarnessId::ClaudeCode]),
        ),
        CoordinatorConfig::default(),
    );
    reopened.execute(LibraryCommand::Refresh {
        generation: reopened.request_refresh()?,
    })?;
    Ok(())
}

/// A Replace that died after moving the user's `CLAUDE.md` aside is finished by recovery, as an
/// interrupted linked install is: the link is made, and the moved file (exactly the reviewed
/// bytes, which the Library keeps) is removed. `CLAUDE.md` is never left missing.
#[test]
fn recovery_finishes_an_interrupted_linked_replace() -> Result<(), Box<dyn Error>> {
    for crash in [
        ReplaceCrash::BeforeLink,
        ReplaceCrash::BeforeQuarantineDeleted,
    ] {
        let taken = taken_fixture(true)?;
        let quarantine = interrupt_replace(&taken, crash)?;
        reopen_and_refresh(&taken)?;
        assert!(
            fs::symlink_metadata(taken.claude_md())
                .is_ok_and(|metadata| metadata.file_type().is_symlink()),
            "{crash:?}: CLAUDE.md is the link"
        );
        assert_eq!(
            fs::canonicalize(taken.claude_md())?,
            fs::canonicalize(taken.home.path().join(".codex/AGENTS.md"))?,
            "{crash:?}"
        );
        assert!(!quarantine.exists(), "{crash:?}: the moved file is removed");
        assert!(
            LibraryStore::open(taken.library.path())?
                .operations(Some(OperationLedgerState::RecoveryRequired))?
                .is_empty(),
            "{crash:?}: the Replace is recorded complete"
        );
        assert!(
            taken
                .detail()?
                .installation_receipts
                .iter()
                .any(|receipt| receipt.target_id == taken.claude.id),
            "{crash:?}"
        );
    }
    Ok(())
}

/// A quarantined file whose bytes are no longer the reviewed ones is never deleted.
#[test]
fn recovery_keeps_a_quarantined_file_that_changed() -> Result<(), Box<dyn Error>> {
    let taken = taken_fixture(true)?;
    let quarantine = interrupt_replace(&taken, ReplaceCrash::BeforeQuarantineDeleted)?;
    fs::write(&quarantine, "# Edited since review\n")?;
    reopen_and_refresh(&taken)?;
    assert_eq!(fs::read_to_string(&quarantine)?, "# Edited since review\n");
    Ok(())
}

/// Opens the Library again, finds the interrupted Replace, checks recovery cannot finish it (the
/// Codex copy it links to changed), and resolves it as failed.
fn resolve_blocked_replace_as_failed(taken: &Taken) -> Result<(), Box<dyn Error>> {
    fs::write(
        taken.home.path().join(".codex/AGENTS.md"),
        "# Edited in Codex\n",
    )?;
    reopen_and_refresh(taken)?;
    let backend = SqliteLibraryBackend::with_harness_configuration(
        taken.library.path(),
        HarnessEnvironment::for_home(taken.home.path()),
        HarnessConfiguration::new(true, [HarnessId::Codex, HarnessId::ClaudeCode]),
    );
    let operation = LibraryStore::open(taken.library.path())?
        .operation("interrupted-replace")?
        .ok_or("the interrupted Replace is missing")?;
    assert_eq!(operation.state, OperationLedgerState::RecoveryRequired);
    let inspection = backend.inspect_operation(&operation)?;
    assert_eq!(inspection.target, RecoveryTargetObservation::Blocked);
    assert_eq!(inspection.recommendation, RecoveryRecommendation::Review);
    let resolving = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        backend,
        CoordinatorConfig::default(),
    );
    resolving.execute(LibraryCommand::Mutate {
        generation: resolving.current_generation()?,
        mutation: LibraryMutation::ResolveRecovery {
            operation_id: operation.operation_id,
            resolution: RecoveryResolution::Failed,
            reason: "the Codex copy changed".into(),
        },
    })?;
    Ok(())
}

/// A Replace recovery cannot finish, resolved as failed, puts the user's `CLAUDE.md` back with
/// its original bytes.
#[test]
fn a_failed_interrupted_replace_restores_the_moved_file() -> Result<(), Box<dyn Error>> {
    let taken = taken_fixture(true)?;
    let quarantine = interrupt_replace(&taken, ReplaceCrash::BeforeLink)?;
    resolve_blocked_replace_as_failed(&taken)?;
    assert_eq!(
        fs::read_to_string(taken.claude_md()).ok().as_deref(),
        Some(USER_NOTES),
        "CLAUDE.md is back"
    );
    assert!(
        !fs::symlink_metadata(taken.claude_md())?
            .file_type()
            .is_symlink()
    );
    assert!(!quarantine.exists(), "the moved file is not left behind");
    Ok(())
}

/// Restoring never overwrites: with something at `CLAUDE.md` again, the moved file stays.
#[test]
fn a_failed_interrupted_replace_never_overwrites_the_alias() -> Result<(), Box<dyn Error>> {
    let taken = taken_fixture(true)?;
    let quarantine = interrupt_replace(&taken, ReplaceCrash::BeforeLink)?;
    fs::write(taken.claude_md(), "# Written since\n")?;
    resolve_blocked_replace_as_failed(&taken)?;
    assert_eq!(fs::read_to_string(taken.claude_md())?, "# Written since\n");
    assert_eq!(fs::read_to_string(&quarantine)?, USER_NOTES);
    Ok(())
}
