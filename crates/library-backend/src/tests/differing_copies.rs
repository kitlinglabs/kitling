//! A Harness copy joined to a Library Resource by name whose content differs:
//! it stays the user's copy, compared with the Library
//! version it joined, and Kitling lists the Target as theirs instead of delivering there.

use super::*;
use domain::resource::{Resource, SourceStatus};
use domain::revision::RevisionOrigin;
use std::error::Error;

const LIBRARY_SKILL: &str =
    "---\nname: code-review\ndescription: Library review\n---\n\n# Library review";
const USER_SKILL: &str =
    "---\nname: code-review\ndescription: My own review\n---\n\n# My own review\n";

struct CopyFixture {
    library: tempfile::TempDir,
    home: tempfile::TempDir,
    environment: HarnessEnvironment,
    coordinator: LibraryCoordinator<SqliteLibraryBackend>,
}

impl CopyFixture {
    /// A Library `code-review` Skill created in Kitling and the user's own copy at `copy`
    /// (relative to the home) holding `content`. Nothing is adopted yet.
    fn new(copy: &str, content: &str) -> Result<Self, Box<dyn Error>> {
        let library = tempdir()?;
        let home = tempdir()?;
        for root in [".claude", ".codex", ".cursor", ".agents"] {
            fs::create_dir_all(home.path().join(root).join("skills"))?;
        }
        ResourceAuthoring::default().create_resource(
            library.path(),
            CreateResourceInput {
                description: "Library review".to_owned(),
                ..skill_input("code-review", LIBRARY_SKILL)
            },
        )?;
        let copy = home.path().join(copy);
        fs::create_dir_all(&copy)?;
        fs::write(copy.join("SKILL.md"), content)?;
        let environment = HarnessEnvironment::for_home(home.path());
        let coordinator = LibraryCoordinator::new(
            LibraryId::from_u128(1),
            SqliteLibraryBackend::new(library.path(), environment.clone()),
            CoordinatorConfig::default(),
        );
        Ok(Self {
            library,
            home,
            environment,
            coordinator,
        })
    }

    fn resource(&self) -> Result<Resource, Box<dyn Error>> {
        let snapshot = load_test_snapshot(self.library.path())?;
        assert_eq!(snapshot.resources.len(), 1, "the copy joined by name");
        Ok(snapshot.resources[0].clone())
    }

    /// Observes every Harness and adopts what it found, as the desktop's refresh does.
    fn scan_and_adopt(&self) -> Result<Vec<domain::discovery::DiscoveryCandidate>, Box<dyn Error>> {
        let CommandResult::SourceRefresh { result, .. } =
            self.coordinator.execute(LibraryCommand::ObserveSources {
                generation: self.coordinator.current_generation()?,
                request: SourceRefreshRequest::full_scan(),
            })?
        else {
            return Err("source observation did not complete".into());
        };
        let candidates = result
            .candidates
            .into_iter()
            .map(|candidate| candidate.candidate)
            .collect::<Vec<_>>();
        self.coordinator.execute(LibraryCommand::Mutate {
            generation: self.coordinator.current_generation()?,
            mutation: LibraryMutation::AdoptNativeResources {
                candidates: candidates.clone().into_boxed_slice(),
            },
        })?;
        Ok(candidates)
    }

    /// Plans every Target of the Resource as automatic Harness reconciliation does and applies
    /// each plan it would apply.
    fn deliver_automatically(&self) -> Result<usize, Box<dyn Error>> {
        let mut snapshot = load_test_snapshot(self.library.path())?;
        apply_harness_inventory(&mut snapshot, &self.environment);
        let mut applied = 0;
        for target in snapshot.targets {
            let resource = self.resource()?;
            if !target.available || !target.supports_kind(resource.kind) {
                continue;
            }
            let planned = self
                .coordinator
                .execute(LibraryCommand::PrepareInstallPlan {
                    generation: self.coordinator.current_generation()?,
                    resource_id: storage::test_support::test_id::<ResourceId>(resource.id.clone()),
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
            if !plan.needs_automatic_delivery(&resource) {
                continue;
            }
            self.coordinator.execute(LibraryCommand::Mutate {
                generation: self.coordinator.current_generation()?,
                mutation: LibraryMutation::Install {
                    plan: Box::new(plan.into_plan()),
                },
            })?;
            applied += 1;
        }
        Ok(applied)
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

    /// The user Targets where the user's own copy wins over Kitling's plugin copy.
    fn own_copy_targets(&self) -> Result<Vec<String>, Box<dyn Error>> {
        let mut snapshot = load_test_snapshot(self.library.path())?;
        apply_harness_inventory(&mut snapshot, &self.environment);
        let backend = SqliteLibraryBackend::new(self.library.path(), self.environment.clone());
        Ok(backend.own_copy_targets(&self.resource()?, &snapshot.projects, &snapshot.targets))
    }

    fn claude_user_target(&self) -> Result<String, Box<dyn Error>> {
        let mut snapshot = load_test_snapshot(self.library.path())?;
        apply_harness_inventory(&mut snapshot, &self.environment);
        Ok(snapshot
            .targets
            .iter()
            .find(|target| target.harness == HarnessId::ClaudeCode && target.scope == Scope::User)
            .ok_or("no Claude Code target")?
            .id
            .to_string())
    }
}

/// The joined copy stays the user's: in sync, with the Library version it joined as its baseline,
/// never adopted into the Library, never overwritten, and its Target listed as their own copy,
/// across rescans and automatic delivery.
#[test]
fn a_same_name_copy_with_other_content_stays_and_is_listed_as_an_own_copy()
-> Result<(), Box<dyn Error>> {
    let copy = ".claude/skills/code-review";
    let fixture = CopyFixture::new(copy, USER_SKILL)?;
    for _ in 0..2 {
        fixture.scan_and_adopt()?;
        fixture.deliver_automatically()?;
        let resource = fixture.resource()?;
        assert_eq!(
            fixture.library_text()?,
            LIBRARY_SKILL,
            "the Library is kept"
        );
        let copies = resource
            .sources
            .iter()
            .filter(|source| source.logical_path.ends_with(copy))
            .collect::<Vec<_>>();
        assert!(!copies.is_empty(), "the copy joined the Resource");
        for source in copies {
            assert_eq!(source.status, SourceStatus::InSync, "{source:?}");
            assert!(
                domain::bundle_digest::bundle_digest_matches(
                    &source.adopted_digest,
                    &resource.files
                ),
                "the baseline is the Library version the copy joined"
            );
        }
        assert_eq!(
            fs::read_to_string(fixture.home.path().join(copy).join("SKILL.md"))?,
            USER_SKILL
        );
        assert_eq!(fixture.own_copy_targets()?, [fixture.claude_user_target()?]);
    }
    Ok(())
}

const EDITED_SKILL: &str =
    "---\nname: code-review\ndescription: Library review\n---\n\n# Library review, edited";

impl CopyFixture {
    /// Saves `content` as the Library's next version, as the editor does.
    fn edit_library(&self, content: &str) -> Result<(), Box<dyn Error>> {
        let resource = self.resource()?;
        self.coordinator.execute(LibraryCommand::Mutate {
            generation: self.coordinator.current_generation()?,
            mutation: LibraryMutation::UpdateResource {
                input: UpdateResourceInput {
                    id: resource.id.clone(),
                    name: resource.name.clone(),
                    description: resource.description.clone(),
                    content: content.to_owned(),
                    tags: resource.tags.clone(),
                    invocation_policy: resource.invocation_policy,
                },
                precondition: current_precondition(&self.coordinator, &resource.id)?,
            },
        })?;
        Ok(())
    }

    fn detail(&self) -> Result<engine::read_models::ResourceDetail, Box<dyn Error>> {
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

    fn codex_user_target(&self) -> Result<String, Box<dyn Error>> {
        let mut snapshot = load_test_snapshot(self.library.path())?;
        apply_harness_inventory(&mut snapshot, &self.environment);
        Ok(snapshot
            .targets
            .iter()
            .find(|target| target.harness == HarnessId::Codex && target.scope == Scope::User)
            .ok_or("no Codex target")?
            .id
            .to_string())
    }
}

/// The Library's skill and the user's `~/.agents` copy of it that sets Codex's own invocation
/// policy (`agents/openai.yaml`) and is otherwise the same.
const CODEX_COPY: &str = ".agents/skills/code-review";
const CODEX_POLICY: &str = "policy:\n  allow_implicit_invocation: true\n";

fn codex_copy_fixture(skill: &str) -> Result<CopyFixture, Box<dyn Error>> {
    let fixture = CopyFixture::new(CODEX_COPY, skill)?;
    let agents = fixture.home.path().join(CODEX_COPY).join("agents");
    fs::create_dir_all(&agents)?;
    fs::write(agents.join("openai.yaml"), CODEX_POLICY)?;
    Ok(fixture)
}

/// A copy that differs from the Library only by a harness's invocation keys is Kitling's to
/// update: after a Library edit, automatic delivery writes the edit there and nothing is listed
/// as taken.
#[cfg(unix)]
#[test]
fn a_copy_differing_only_by_invocation_keys_is_updated_after_an_edit() -> Result<(), Box<dyn Error>>
{
    let fixture = codex_copy_fixture(LIBRARY_SKILL)?;
    fixture.scan_and_adopt()?;
    fixture.deliver_automatically()?;
    fixture.edit_library(EDITED_SKILL)?;
    fixture.deliver_automatically()?;
    let delivered = fs::read_to_string(fixture.home.path().join(CODEX_COPY).join("SKILL.md"))?;
    assert!(
        delivered.contains("# Library review, edited"),
        "the edit reached the copy: {delivered}"
    );
    let detail = fixture.detail()?;
    assert!(detail.taken_copies.is_empty(), "{:?}", detail.taken_copies);
    Ok(())
}

/// A copy with the user's own body edits is not listed in residual `taken_copies` (automatic
/// reconciliation backs it up and syncs it via `TakeOverCopies`, never clobbering it via plain
/// `Install` without saving a copy first).
#[cfg(unix)]
#[test]
fn a_copy_with_body_edits_is_saved_and_synced_rather_than_asking() -> Result<(), Box<dyn Error>> {
    let fixture = codex_copy_fixture(USER_SKILL)?;
    fixture.scan_and_adopt()?;
    fixture.deliver_automatically()?;
    fixture.edit_library(EDITED_SKILL)?;
    // Plain Install refuses `SourceChanged` without backup; residual `taken_copies` is empty
    // because automatic reconciliation backs up and syncs via `TakeOverCopies`.
    fixture.deliver_automatically()?;
    assert_eq!(
        fs::read_to_string(fixture.home.path().join(CODEX_COPY).join("SKILL.md"))?,
        USER_SKILL
    );
    let detail = fixture.detail()?;
    assert!(
        detail.taken_copies.is_empty(),
        "non-residual differing copy is not in taken_copies: {:?}",
        detail.taken_copies
    );
    let resource_id = fixture.resource()?.id.clone();
    let head_before = LibraryStore::open(fixture.library.path())?
        .resource_head(&resource_id)?
        .ok_or("head missing")?;
    let published_before = LibraryStore::open(fixture.library.path())?
        .resource_revisions(resource_id.as_str(), 10)?
        .len();
    fixture.coordinator.execute(LibraryCommand::Mutate {
        generation: fixture.coordinator.current_generation()?,
        mutation: LibraryMutation::TakeOverCopies {
            resource_id: resource_id.clone(),
            target_ids: vec![fixture.codex_user_target()?],
        },
    })?;
    let delivered = fs::read_to_string(fixture.home.path().join(CODEX_COPY).join("SKILL.md"))?;
    assert!(
        delivered.contains("# Library review, edited"),
        "{delivered}"
    );
    assert_one_saved_copy(
        fixture.library.path(),
        &resource_id,
        &head_before,
        published_before,
        None,
        USER_SKILL,
    )?;
    assert_eq!(fixture.detail()?.recent_saved_copies.len(), 1);
    Ok(())
}

/// A copy that joined by name with other content and is edited again later is never adopted as
/// the head; instead observation saves the edit as a saved copy and writes Kitling's version
/// over it, deduplicating across repeated passes.
#[test]
fn a_joined_copy_edited_again_is_saved_and_synced() -> Result<(), Box<dyn Error>> {
    let fixture = CopyFixture::new(CODEX_COPY, USER_SKILL)?;
    fixture.scan_and_adopt()?;
    fixture.deliver_automatically()?;
    let resource_id = fixture.resource()?.id.clone();
    let head_before = LibraryStore::open(fixture.library.path())?
        .resource_head(&resource_id)?
        .ok_or("head missing")?;
    let published_before = LibraryStore::open(fixture.library.path())?
        .resource_revisions(resource_id.as_str(), 10)?
        .len();
    let edited = format!("{USER_SKILL}\nEdited again.\n");
    fs::write(
        fixture.home.path().join(CODEX_COPY).join("SKILL.md"),
        &edited,
    )?;
    for _ in 0..2 {
        fixture.scan_and_adopt()?;
        fixture.deliver_automatically()?;
        assert_eq!(fixture.library_text()?, LIBRARY_SKILL, "never adopted");
        let on_disk = fs::read_to_string(fixture.home.path().join(CODEX_COPY).join("SKILL.md"))?;
        assert!(
            on_disk.contains("# Library review"),
            "synced to Kitling's version: {on_disk}"
        );
        let detail = fixture.detail()?;
        assert!(detail.taken_copies.is_empty(), "{:?}", detail.taken_copies);
    }
    assert_one_saved_copy(
        fixture.library.path(),
        &resource_id,
        &head_before,
        published_before,
        None,
        &edited,
    )?;
    Ok(())
}

/// Asserts that taking over a copy left the head and published revision count unchanged, added
/// no `Restored` row, and recorded exactly one saved-copy revision on `head_before` holding
/// `expected_content`.
fn assert_one_saved_copy(
    library: &Path,
    resource_id: &ResourceId,
    head_before: &domain::lineage::ResourceHead,
    published_before: usize,
    expected_harness: Option<HarnessId>,
    expected_content: &str,
) -> Result<(), Box<dyn Error>> {
    let mut store = LibraryStore::open(library)?;
    assert_eq!(
        store.resource_head(resource_id)?,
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
    assert_eq!(saved.len(), 1, "exactly one saved copy row: {history:?}");
    assert_eq!(
        saved[0].parents.as_slice(),
        std::slice::from_ref(&head_before.revision_id)
    );
    assert!(
        match (saved[0].origin(), expected_harness) {
            (Some(RevisionOrigin::SavedFromHarness { harness, .. }), Some(expected)) => {
                *harness == expected
            }
            (Some(RevisionOrigin::SavedFromHarness { .. }), None) => true,
            _ => false,
        },
        "{:?}",
        saved[0].origin()
    );
    assert!(
        history
            .iter()
            .all(|revision| !matches!(revision.origin(), Some(RevisionOrigin::Restored { .. }))),
        "no Restored row: {history:?}"
    );
    assert!(
        store.revision_holds_file(
            resource_id,
            &harnesses::fingerprint::sha256(expected_content.as_bytes()),
        )?,
        "the copy is kept as a saved copy"
    );
    Ok(())
}

/// Use Kitling's version saves the user's copy as a saved copy, leaves the Library's head
/// unchanged without adding a `Restored` row, and writes the Library's version over the copy,
/// which is then Kitling's to update.
#[cfg(unix)]
#[test]
fn using_kitlings_version_keeps_the_copy_as_a_version_and_updates_it() -> Result<(), Box<dyn Error>>
{
    let fixture = codex_copy_fixture(USER_SKILL)?;
    fixture.scan_and_adopt()?;
    fixture.edit_library(EDITED_SKILL)?;
    let target_ids = vec![fixture.codex_user_target()?];
    let resource_id = fixture.resource()?.id.clone();
    let mut store = LibraryStore::open(fixture.library.path())?;
    let head_before = store
        .resource_head(&resource_id)?
        .ok_or("head missing before take over")?;
    let published_before = store.resource_revisions(resource_id.as_str(), 10)?.len();
    drop(store);

    fixture.coordinator.execute(LibraryCommand::Mutate {
        generation: fixture.coordinator.current_generation()?,
        mutation: LibraryMutation::TakeOverCopies {
            resource_id: resource_id.clone(),
            target_ids,
        },
    })?;
    assert_eq!(fixture.library_text()?, EDITED_SKILL, "the head stays");
    let delivered = fs::read_to_string(fixture.home.path().join(CODEX_COPY).join("SKILL.md"))?;
    assert!(
        delivered.contains("# Library review, edited"),
        "{delivered}"
    );
    assert_one_saved_copy(
        fixture.library.path(),
        &resource_id,
        &head_before,
        published_before,
        None,
        USER_SKILL,
    )?;
    assert_eq!(
        fixture.detail()?.taken_copies,
        [] as [engine::read_models::TakenCopy; 0]
    );
    fixture.edit_library(LIBRARY_SKILL)?;
    fixture.deliver_automatically()?;
    let delivered = fs::read_to_string(fixture.home.path().join(CODEX_COPY).join("SKILL.md"))?;
    assert!(
        !delivered.contains("edited"),
        "later edits reach it: {delivered}"
    );
    Ok(())
}

/// Keep theirs: automatic delivery skips the excluded Target and leaves its copy untouched.
#[cfg(unix)]
#[test]
fn keeping_theirs_stops_listing_the_copy() -> Result<(), Box<dyn Error>> {
    let fixture = codex_copy_fixture(USER_SKILL)?;
    fixture.scan_and_adopt()?;
    let resource_id = fixture.resource()?.id.clone();
    let codex = fixture.codex_user_target()?;
    fixture.coordinator.execute(LibraryCommand::Mutate {
        generation: fixture.coordinator.current_generation()?,
        mutation: LibraryMutation::ExcludeTarget {
            resource_id: resource_id.clone(),
            target_id: codex.clone(),
        },
    })?;
    assert_eq!(
        fixture.detail()?.taken_copies,
        [] as [engine::read_models::TakenCopy; 0]
    );
    assert!(
        fixture
            .coordinator
            .execute(LibraryCommand::Mutate {
                generation: fixture.coordinator.current_generation()?,
                mutation: LibraryMutation::TakeOverCopies {
                    resource_id,
                    target_ids: vec![codex],
                },
            })
            .is_err(),
        "excluded target is never overwritten"
    );
    assert_eq!(
        fs::read_to_string(fixture.home.path().join(CODEX_COPY).join("SKILL.md"))?,
        USER_SKILL
    );
    Ok(())
}

/// Syncing on the user's own copy beside Kitling's plugin keeps it as a saved copy
/// and moves it into the plugin: the plugin's copy holds the Library's version and theirs goes.
#[cfg(unix)]
#[test]
fn using_kitlings_version_moves_a_copy_beside_the_plugin_into_it() -> Result<(), Box<dyn Error>> {
    let copy = ".claude/skills/code-review";
    let fixture = CopyFixture::new(copy, USER_SKILL)?;
    fixture.scan_and_adopt()?;
    fixture.deliver_automatically()?;
    let claude = fixture.claude_user_target()?;
    assert_eq!(fixture.own_copy_targets()?, std::slice::from_ref(&claude));
    assert!(
        fixture.detail()?.taken_copies.is_empty(),
        "beside-plugin copy is no longer a residual taken copy"
    );
    let resource_id = fixture.resource()?.id.clone();
    let mut store = LibraryStore::open(fixture.library.path())?;
    let head_before = store
        .resource_head(&resource_id)?
        .ok_or("head missing before take over")?;
    let published_before = store.resource_revisions(resource_id.as_str(), 10)?.len();
    drop(store);
    fixture.coordinator.execute(LibraryCommand::Mutate {
        generation: fixture.coordinator.current_generation()?,
        mutation: LibraryMutation::TakeOverCopies {
            resource_id: resource_id.clone(),
            target_ids: vec![claude],
        },
    })?;
    assert_eq!(fixture.library_text()?, LIBRARY_SKILL, "the head stays");
    assert!(!fixture.home.path().join(copy).exists(), "their copy moved");
    let plugin_copy = fs::read_to_string(
        fixture
            .home
            .path()
            .join(".claude/skills/kitling/skills/code-review/SKILL.md"),
    )?;
    assert!(plugin_copy.ends_with("# Library review\n"), "{plugin_copy}");
    assert_one_saved_copy(
        fixture.library.path(),
        &resource_id,
        &head_before,
        published_before,
        Some(HarnessId::ClaudeCode),
        USER_SKILL,
    )?;
    assert_eq!(fixture.own_copy_targets()?, [] as [std::string::String; 0]);
    Ok(())
}

/// The user's own copy of a Command is one file (`OpenCode`'s `commands/fix-lint.md`), not a
/// folder. Use Kitling's version keeps that file as a version, writes the Library's version over
/// it, and the copy stops being listed as theirs; the files beside it are left alone.
#[cfg(unix)]
#[test]
#[allow(clippy::too_many_lines)]
fn using_kitlings_version_takes_over_a_commands_own_file() -> Result<(), Box<dyn Error>> {
    const LIBRARY_COMMAND: &str = "---\ndescription: Fix every lint finding\ndisable-model-invocation: true\n---\n\nFix every lint finding reported for the current change.\n";
    const USER_COMMAND: &str = "---\ndescription: Fix the lint findings\n---\n\nFix the lint findings reported for the current change.\n";
    let library = tempdir()?;
    let home = tempdir()?;
    // Pi's prompt, stating the most about the Command, is the version the Library takes;
    // OpenCode's file has other text, so it joins by name as the user's own copy.
    let prompts = home.path().join(".pi/agent/prompts");
    fs::create_dir_all(&prompts)?;
    fs::write(prompts.join("fix-lint.md"), LIBRARY_COMMAND)?;
    let commands = home.path().join(".config/opencode/commands");
    fs::create_dir_all(&commands)?;
    fs::write(commands.join("fix-lint.md"), USER_COMMAND)?;
    fs::write(commands.join("other.md"), "Another command.\n")?;
    let environment = HarnessEnvironment::for_home(home.path());
    let coordinator = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        SqliteLibraryBackend::new(library.path(), environment),
        CoordinatorConfig::default(),
    );
    let CommandResult::SourceRefresh { result, .. } =
        coordinator.execute(LibraryCommand::ObserveSources {
            generation: coordinator.current_generation()?,
            request: SourceRefreshRequest::full_scan(),
        })?
    else {
        return Err("source observation did not complete".into());
    };
    coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::AdoptNativeResources {
            candidates: result
                .candidates
                .into_iter()
                .map(|candidate| candidate.candidate)
                .collect(),
        },
    })?;
    let snapshot = load_test_snapshot(library.path())?;
    let fix_lint = snapshot
        .resources
        .iter()
        .filter(|resource| resource.slug.as_str() == "fix-lint")
        .collect::<Vec<_>>();
    let [resource] = fix_lint.as_slice() else {
        return Err(format!("expected one fix-lint Command: {fix_lint:?}").into());
    };
    assert_eq!(resource.kind, ResourceKind::Command);
    let resource_id = resource.id.clone();
    let detail = || -> Result<engine::read_models::ResourceDetail, Box<dyn Error>> {
        let CommandResult::Resource { detail, .. } =
            coordinator.execute(LibraryCommand::ReadResourceReview {
                generation: coordinator.current_generation()?,
                resource_id: resource_id.clone(),
            })?
        else {
            return Err("Resource detail read did not complete".into());
        };
        Ok(*detail)
    };
    let opencode_target = detail()?
        .targets
        .into_iter()
        .find(|target| target.harness == HarnessId::OpenCode && target.scope == Scope::User)
        .ok_or("no OpenCode user target")?
        .id
        .to_string();
    assert!(
        detail()?.taken_copies.is_empty(),
        "differing command file is no longer a residual taken copy"
    );

    let mut store = LibraryStore::open(library.path())?;
    let head_before = store
        .resource_head(&resource_id)?
        .ok_or("head missing before take over")?;
    let published_before = store.resource_revisions(resource_id.as_str(), 10)?.len();
    drop(store);

    coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::TakeOverCopies {
            resource_id: resource_id.clone(),
            target_ids: vec![opencode_target],
        },
    })?;

    let delivered = fs::read_to_string(commands.join("fix-lint.md"))?;
    assert!(
        delivered.contains("Fix every lint finding reported"),
        "Kitling's version reached the file: {delivered}"
    );
    assert_one_saved_copy(
        library.path(),
        &resource_id,
        &head_before,
        published_before,
        Some(HarnessId::OpenCode),
        USER_COMMAND,
    )?;
    assert_eq!(
        fs::read_to_string(commands.join("other.md"))?,
        "Another command.\n"
    );
    assert!(
        detail()?.taken_copies.is_empty(),
        "{:?}",
        detail()?.taken_copies
    );
    Ok(())
}

/// Plans `resource_id` at `target` as automatic Harness reconciliation does and applies the plan
/// when it would; whether it did.
fn deliver_automatically_to(
    library: &Path,
    environment: &HarnessEnvironment,
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    resource_id: &ResourceId,
    target: &HarnessTarget,
) -> Result<bool, Box<dyn Error>> {
    let mut snapshot = load_test_snapshot(library)?;
    apply_harness_inventory(&mut snapshot, environment);
    let resource = snapshot
        .resources
        .iter()
        .find(|resource| resource.id == *resource_id)
        .ok_or("the Resource is gone")?;
    let CommandResult::TargetInstallPlan { plan, .. } =
        coordinator.execute(LibraryCommand::PrepareInstallPlan {
            generation: coordinator.current_generation()?,
            resource_id: resource_id.clone(),
            target_id: target.id.to_string(),
            expected_target_root: target
                .install_root(resource.kind)
                .to_string_lossy()
                .into_owned(),
            precondition: current_precondition(coordinator, resource_id)?,
            targets: None,
        })?
    else {
        return Err("the install was not planned".into());
    };
    if !plan.needs_automatic_delivery(resource) {
        return Ok(false);
    }
    coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::Install {
            plan: Box::new(plan.into_plan()),
        },
    })?;
    Ok(true)
}

/// A Library and home with Claude Code chosen, and the coordinator over them.
type ClaudeLibrary = (
    tempfile::TempDir,
    tempfile::TempDir,
    HarnessEnvironment,
    LibraryCoordinator<SqliteLibraryBackend>,
);

/// The Skill `fix-lint` (holding `skill`) and a Command of the same name, created in a Library
/// with Claude Code chosen and its plugins checked. Nothing is delivered yet.
fn command_and_skill_of_one_name(skill: &str) -> Result<ClaudeLibrary, Box<dyn Error>> {
    let library = tempdir()?;
    let home = tempdir()?;
    for root in [".claude", ".codex", ".cursor", ".agents"] {
        fs::create_dir_all(home.path().join(root).join("skills"))?;
    }
    let authoring = ResourceAuthoring::default();
    authoring.create_resource(library.path(), skill_input("fix-lint", skill))?;
    authoring.create_resource(
        library.path(),
        CreateResourceInput {
            kind: ResourceKind::Command,
            description: "Fix lint".to_owned(),
            ..skill_input(
                "fix-lint",
                "Fix every lint finding reported for the current change.\n",
            )
        },
    )?;
    let environment = HarnessEnvironment::for_home(home.path());
    let coordinator = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        SqliteLibraryBackend::with_harness_configuration(
            library.path(),
            environment.clone(),
            HarnessConfiguration::new(true, [HarnessId::ClaudeCode]),
        ),
        CoordinatorConfig::default(),
    );
    coordinator.execute(LibraryCommand::ObservePlugins {
        generation: coordinator.current_generation()?,
    })?;
    Ok((library, home, environment, coordinator))
}

/// A Command and a Skill share the name `fix-lint`, and Claude Code reads both from one folder in
/// Kitling's plugin, which holds the Skill. The Command's detail names the Skill as the folder's
/// holder, and Use Kitling's version there is refused without writing anything: one Resource's
/// version never replaces another's copy.
#[cfg(unix)]
#[test]
fn a_folder_held_by_another_resource_of_the_same_name_is_named_and_never_taken_over()
-> Result<(), Box<dyn Error>> {
    let (library, home, environment, coordinator) = command_and_skill_of_one_name(
        "---\nname: fix-lint\ndescription: Fix lint\n---\n\n# Fix lint as a skill\n",
    )?;
    let mut snapshot = load_test_snapshot(library.path())?;
    apply_harness_inventory(&mut snapshot, &environment);
    let id_of = |kind: ResourceKind| {
        snapshot
            .resources
            .iter()
            .find(|resource| resource.kind == kind)
            .map(|resource| resource.id.clone())
            .ok_or("missing fix-lint")
    };
    let skill_id = id_of(ResourceKind::Skill)?;
    let command_id = id_of(ResourceKind::Command)?;
    let claude_target = snapshot
        .targets
        .iter()
        .find(|target| target.harness == HarnessId::ClaudeCode && target.scope == Scope::User)
        .ok_or("no Claude Code target")?;
    let claude = claude_target.id.to_string();
    let deliver = |resource_id| {
        deliver_automatically_to(
            library.path(),
            &environment,
            &coordinator,
            resource_id,
            claude_target,
        )
    };
    assert!(
        deliver(&skill_id)?,
        "the Skill reaches Claude Code's plugin"
    );
    let plugin_copy = home
        .path()
        .join(".claude/skills/kitling/skills/fix-lint/SKILL.md");
    let skills_copy = fs::read_to_string(&plugin_copy)?;
    assert!(
        skills_copy.contains("# Fix lint as a skill"),
        "{skills_copy}"
    );
    assert!(!deliver(&command_id)?, "the Command never writes over it");
    assert_eq!(fs::read_to_string(&plugin_copy)?, skills_copy);

    let detail = || -> Result<engine::read_models::ResourceDetail, Box<dyn Error>> {
        let CommandResult::Resource { detail, .. } =
            coordinator.execute(LibraryCommand::ReadResourceReview {
                generation: coordinator.current_generation()?,
                resource_id: command_id.clone(),
            })?
        else {
            return Err("Resource detail read did not complete".into());
        };
        Ok(*detail)
    };
    let taken = detail()?.taken_copies;
    let held = taken
        .iter()
        .find(|copy| copy.target_ids.contains(&claude))
        .ok_or_else(|| format!("Claude Code's folder is listed: {taken:?}"))?;
    assert_eq!(
        held.reason,
        engine::read_models::TakenCopyReason::NameInUse(engine::read_models::OtherResource {
            resource_id: skill_id,
            name: "fix-lint".to_owned(),
            kind: ResourceKind::Skill,
        })
    );

    let command_head = LibraryStore::open(library.path())?.resource_head(&command_id)?;
    let refused = coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::TakeOverCopies {
            resource_id: command_id.clone(),
            target_ids: vec![claude],
        },
    });
    assert!(
        matches!(
            &refused,
            Err(CoordinatorError::Backend {
                source: SqliteLibraryBackendError::Index(LibraryError::Conflict(message)),
                ..
            }) if message == "the skill “fix-lint” already uses this name there"
        ),
        "{refused:?}"
    );
    assert_eq!(
        fs::read_to_string(&plugin_copy)?,
        skills_copy,
        "the Skill's copy stays"
    );
    assert_eq!(
        LibraryStore::open(library.path())?.resource_head(&command_id)?,
        command_head,
        "no version was recorded"
    );
    Ok(())
}

/// One Command delivered by Kitling to every tool, each in its own format: Codex's prompt has
/// no frontmatter, so it carries neither the description nor "never run by the model", while
/// `OpenCode`'s and Pi's copies carry both. A new Library over that home takes the fullest copy as
/// its version, and every copy that is what Kitling writes for its tool stays Kitling's: none is
/// listed as the person's own.
#[cfg(unix)]
#[test]
fn copies_of_one_command_in_each_tools_format_are_all_kitlings() -> Result<(), Box<dyn Error>> {
    let (command, detail) = adopt_fix_lint_copies(FIX_LINT_BODY)?;
    assert_eq!(command.kind, ResourceKind::Command);
    assert_eq!(
        command.description, FIX_LINT_DESCRIPTION,
        "the fullest copy's description"
    );
    assert!(
        !command.invocation_policy.allow_model_invocation,
        "the fullest copy's invocation policy: the model never runs it"
    );
    assert_eq!(
        command.sources.len(),
        3,
        "every copy joined: {:?}",
        command.sources
    );
    assert!(
        detail.taken_copies.is_empty() && detail.own_copy_targets.is_empty(),
        "no copy is the person's own: {:?} {:?}",
        detail.taken_copies,
        detail.own_copy_targets
    );
    Ok(())
}

/// The Codex prompt holds the body alone, so only its text differs from the Library; it is not
/// a residual taken copy, and automatic sync saves it into Version history before overwriting.
#[cfg(unix)]
#[test]
fn a_codex_prompt_with_other_text_differs_from_library_and_is_not_residual()
-> Result<(), Box<dyn Error>> {
    let (command, detail) = adopt_fix_lint_copies(
        "Fix every lint finding reported for the current change, then run the linter again.\n",
    )?;
    assert_eq!(command.description, FIX_LINT_DESCRIPTION);
    assert_eq!(
        command.sources.len(),
        3,
        "every copy joined: {:?}",
        command.sources
    );
    let codex_source = command
        .sources
        .iter()
        .find(|source| source.harness == HarnessId::Codex)
        .ok_or("missing Codex source")?;
    assert_ne!(
        codex_source.observed_digest.as_deref(),
        Some(codex_source.adopted_digest.as_str()),
        "Codex's prompt differs from its baseline"
    );
    assert!(
        detail.taken_copies.is_empty(),
        "differing Codex prompt is auto-synced rather than residual: {:?}",
        detail.taken_copies
    );
    Ok(())
}

const FIX_LINT_BODY: &str = "Fix every lint finding reported for the current change. Do not silence a lint unless the\nfinding is a false positive, and explain each suppression in a comment.\n";
const FIX_LINT_DESCRIPTION: &str = "Fix the lint findings reported for the current change.";

/// Adopts `fix-lint` from Codex's prompt holding `codex`, and from `OpenCode`'s command and Pi's
/// prompt as Kitling writes them for a Command whose body is [`FIX_LINT_BODY`] and which the
/// model never runs. The one Resource and its detail.
fn adopt_fix_lint_copies(
    codex: &str,
) -> Result<(Resource, engine::read_models::ResourceDetail), Box<dyn Error>> {
    let library = tempdir()?;
    let home = tempdir()?;
    let write = |relative: &str, content: String| -> std::io::Result<()> {
        let path = home.path().join(relative);
        fs::create_dir_all(
            path.parent()
                .ok_or_else(|| std::io::Error::other("no parent"))?,
        )?;
        fs::write(path, content)
    };
    write(".codex/prompts/fix-lint.md", codex.to_owned())?;
    write(
        ".config/opencode/commands/fix-lint.md",
        format!(
            "---\ndescription: {FIX_LINT_DESCRIPTION}\nautoinvoke: false\n---\n\n{FIX_LINT_BODY}"
        ),
    )?;
    write(
        ".pi/agent/prompts/fix-lint.md",
        format!(
            "---\ndescription: {FIX_LINT_DESCRIPTION}\ndisable-model-invocation: true\n---\n\n{FIX_LINT_BODY}"
        ),
    )?;
    let environment = HarnessEnvironment::for_home(home.path());
    let coordinator = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        SqliteLibraryBackend::new(library.path(), environment),
        CoordinatorConfig::default(),
    );
    let CommandResult::SourceRefresh { result, .. } =
        coordinator.execute(LibraryCommand::ObserveSources {
            generation: coordinator.current_generation()?,
            request: SourceRefreshRequest::full_scan(),
        })?
    else {
        return Err("source observation did not complete".into());
    };
    coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::AdoptNativeResources {
            candidates: result
                .candidates
                .into_iter()
                .map(|candidate| candidate.candidate)
                .collect(),
        },
    })?;
    let snapshot = load_test_snapshot(library.path())?;
    let [command] = snapshot.resources.as_slice() else {
        return Err(format!("expected one Command: {:?}", snapshot.resources).into());
    };
    let CommandResult::Resource { detail, .. } =
        coordinator.execute(LibraryCommand::ReadResourceReview {
            generation: coordinator.current_generation()?,
            resource_id: command.id.clone(),
        })?
    else {
        return Err("Resource detail read did not complete".into());
    };
    Ok((command.clone(), *detail))
}
