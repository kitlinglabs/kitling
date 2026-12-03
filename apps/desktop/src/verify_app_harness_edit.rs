//! What [`Seed::HarnessEdit`] sets up before a frame (L6, Edited in a harness): Kitling
//! delivers a Skill to harness folders, then the person edits a copy there.
//!
//! An observation takes an edit in, backs up and syncs it, or leaves its receipt modified only
//! once the copy has been quiet for about 30 seconds of real time, which a verify frame never
//! waits. So the seed records what that observation leaves.

use desktop_features::verify::scenario::HarnessEditSeed;
use domain::harness::HarnessId;
use domain::identifiers::ResourceId;
use domain::installation::{InstallationReceipt, InstallationStatus};
use domain::resource::{
    NativeSourceRef, RepresentationFormat, Scope, SourceOwnership, SourceStatus,
};
use engine::commands::{CommandResult, LibraryCommand};
use gpui_verify::app::HookError;
use std::path::Path;

/// The person's edit: one line added to the end of `SKILL.md`.
const ADDED_LINE: &str = "\nAlways name the file and line.\n";

/// Sets up `seed` in the Library at `library`, with harness folders under `home`.
pub(super) fn seed(seed: HarnessEditSeed, library: &Path, home: &Path) -> Result<(), HookError> {
    match seed {
        HarnessEditSeed::TakenIn => {
            let resource_id = code_review(library)?;
            let receipts = deliver(library, home, &resource_id, seed.harnesses())?;
            edit(&receipts, |skill| format!("{skill}{ADDED_LINE}"))?;
            record_edited_in_harness(library, home, &resource_id, &receipts[0], seed.harnesses())
        }
        HarnessEditSeed::Unreadable => {
            let resource_id = code_review(library)?;
            let receipts = deliver(library, home, &resource_id, seed.harnesses())?;
            edit(&receipts, |skill| {
                skill.replacen("---\n", "---\nname: [code-review\n", 1)
            })?;
            mark_modified(library, &receipts)
        }
        HarnessEditSeed::Synced => {
            // In the frame's home, where the frame's runtime reads it: never the process
            // `HOME`, which under `cargo test` is the real user's.
            runtime::preferences::save_agent_write_policy_in(
                home,
                runtime::preferences::AgentWritePolicy::Off,
            )?;
            let resource_id = code_review(library)?;
            let receipts = deliver(library, home, &resource_id, seed.harnesses())?;
            for receipt in &receipts {
                let line = if receipt.harness == HarnessId::Cursor {
                    ADDED_LINE
                } else {
                    "\nKeep each finding to one sentence.\n"
                };
                edit(std::slice::from_ref(receipt), |skill| {
                    format!("{skill}{line}")
                })?;
            }
            mark_modified(library, &receipts)?;
            sync_copies(library, home, &resource_id, &receipts, seed.harnesses())
        }
    }
}

/// The fixture's Code Review.
fn code_review(library: &Path) -> Result<ResourceId, HookError> {
    Ok(storage::library_store::LibraryStore::open(library)?
        .authoritative_snapshot()?
        .resources
        .into_iter()
        .find(|resource| resource.name == "Code Review")
        .ok_or("the fixture has no Code Review")?
        .id
        .clone())
}

/// A runtime over the Library at `library` that delivers to `harnesses` under `home`.
fn open_runtime(
    library: &Path,
    home: &Path,
    harnesses: &[HarnessId],
) -> Result<runtime::library::LibraryRuntime, HookError> {
    let host = runtime::harness_host::HarnessHost::at_home(home, true, harnesses.iter().copied());
    Ok(host.open_library(engine::ids::LibraryLocation {
        id: engine::ids::LibraryId::from_u128(1),
        root: library.to_path_buf(),
    })?)
}

fn read(
    runtime: &runtime::library::LibraryRuntime,
    resource_id: &ResourceId,
) -> Result<engine::read_models::ResourceDetail, HookError> {
    let CommandResult::Resource { detail, .. } = runtime.execute(LibraryCommand::ReadResource {
        generation: runtime.coordinator().current_generation()?,
        resource_id: resource_id.clone(),
    })?
    else {
        return Err("reading the Resource returned another result".into());
    };
    Ok(*detail)
}

/// Delivers `resource_id` to each of `harnesses`' user Targets, and returns their receipts.
fn deliver(
    library: &Path,
    home: &Path,
    resource_id: &ResourceId,
    harnesses: &[HarnessId],
) -> Result<Vec<InstallationReceipt>, HookError> {
    for folder in [
        ".cursor/skills",
        ".codex",
        ".agents/skills",
        ".pi/agent/skills",
    ] {
        std::fs::create_dir_all(home.join(folder))?;
    }
    let runtime = open_runtime(library, home, harnesses)?;
    for harness in harnesses {
        let detail = read(&runtime, resource_id)?;
        let target = detail
            .targets
            .iter()
            .find(|target| {
                target.harness == *harness && target.scope == domain::resource::Scope::User
            })
            .ok_or("the harness is not a Target")?;
        let CommandResult::TargetInstallPlan { plan, .. } =
            runtime.execute(LibraryCommand::PrepareInstallPlan {
                generation: runtime.coordinator().current_generation()?,
                resource_id: resource_id.clone(),
                target_id: target.id.to_string(),
                expected_target_root: target
                    .install_root(detail.resource.kind)
                    .to_string_lossy()
                    .into_owned(),
                precondition: detail.precondition(),
                targets: None,
            })?
        else {
            return Err("planning the delivery returned another result".into());
        };
        runtime.execute(LibraryCommand::Mutate {
            generation: runtime.coordinator().current_generation()?,
            mutation: engine::mutations::LibraryMutation::Install {
                plan: Box::new(plan.into_plan()),
            },
        })?;
    }
    let receipts = read(&runtime, resource_id)?
        .installation_receipts
        .into_iter()
        .filter(|receipt| harnesses.contains(&receipt.harness))
        .collect::<Vec<_>>();
    if receipts.len() != harnesses.len() {
        return Err("the Resource was not delivered to every harness".into());
    }
    Ok(receipts)
}

/// Rewrites each copy's `SKILL.md` through `change`, as the person does in the harness.
fn edit(
    receipts: &[InstallationReceipt],
    change: impl Fn(&str) -> String,
) -> Result<(), HookError> {
    for receipt in receipts {
        let skill = Path::new(&receipt.artifact_root).join("SKILL.md");
        let content = std::fs::read_to_string(&skill)?;
        std::fs::write(&skill, change(&content))?;
    }
    Ok(())
}

/// Records `receipts` as modified, as an observation leaves an edited copy once it settled.
pub(super) fn mark_modified(
    library: &Path,
    receipts: &[InstallationReceipt],
) -> Result<(), HookError> {
    let mut store = storage::library_store::LibraryStore::open(library)?;
    let mut snapshot = store.authoritative_snapshot()?;
    for receipt in &mut snapshot.installation_receipts {
        if receipts.iter().any(|edited| edited.id == receipt.id) {
            receipt.status = InstallationStatus::Modified;
        }
    }
    store.publish_authoritative_snapshot(&snapshot, "verify-harness-edit")?;
    Ok(())
}

/// Records the edited copy as the new head ("Edited in <Harness>") and refreshes its receipt,
/// matching what an observation pass does once a clean edit settles.
fn record_edited_in_harness(
    library: &Path,
    home: &Path,
    resource_id: &ResourceId,
    receipt: &InstallationReceipt,
    harnesses: &[HarnessId],
) -> Result<(), HookError> {
    let runtime = open_runtime(library, home, harnesses)?;
    let detail = read(&runtime, resource_id)?;
    let resource = &detail.resource;
    let skill_bytes = std::fs::read(Path::new(&receipt.artifact_root).join("SKILL.md"))?;
    let source = NativeSourceRef {
        id: format!("delivered:{}", receipt.id),
        harness: receipt.harness,
        scope: Scope::User,
        project_id: None,
        logical_path: receipt.artifact_root.clone(),
        real_path: receipt.artifact_root.clone(),
        format: RepresentationFormat::AgentSkill,
        adopted_digest: resource.bundle_digest.as_str().to_owned(),
        delivered_bundle_digest: None,
        status: SourceStatus::InSync,
        ownership: SourceOwnership::Uncommitted,
        approved_digest: None,
        observed_digest: None,
    };
    storage::authoring::ResourceAuthoring::default().record_copy_revision(
        library,
        resource_id.as_str(),
        resource.bundle_digest.as_str(),
        (&source, storage::authoring::CopyOrigin::EditedInHarness),
        vec![storage::authoring::AdoptedResourceFile {
            relative_path: resource.entrypoint_path.clone(),
            content: skill_bytes,
            executable: false,
            media_type: "text/markdown".to_owned(),
        }],
    )?;
    drop(runtime);
    deliver(library, home, resource_id, harnesses)?;
    Ok(())
}

/// Backs up each edited copy into Version history and syncs Kitling's head over it (arming the
/// one-time D1 sync notice).
fn sync_copies(
    library: &Path,
    home: &Path,
    resource_id: &ResourceId,
    receipts: &[InstallationReceipt],
    harnesses: &[HarnessId],
) -> Result<(), HookError> {
    let runtime = open_runtime(library, home, harnesses)?;
    runtime.execute(LibraryCommand::Mutate {
        generation: runtime.coordinator().current_generation()?,
        mutation: engine::mutations::LibraryMutation::SyncCopies {
            resource_id: resource_id.clone(),
            target_ids: receipts
                .iter()
                .map(|receipt| receipt.target_id.to_string())
                .collect(),
        },
    })?;
    Ok(())
}
