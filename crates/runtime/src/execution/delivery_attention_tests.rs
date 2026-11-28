//! Attention while automatic delivery runs. Saving a new version of a delivered skill (here an
//! eval, as the Add eval sheet does) makes its Harness copies Outdated until the delivery the
//! commit queues writes them. A copy Kitling is about to update is not something the person has
//! to fix: only a copy still not in sync once that delivery has finished needs attention, in the
//! status (the menu-bar notification) and in the Library's Needs attention list alike.

use super::*;
use crate::execution::writes::settle_mutation;
use domain::identifiers::ResourceId;
use engine::mutations::{LibraryMutation, MutationOutcome};
use engine::queries::ResourcePageRequest;
use engine::read_models::LibraryStatusReadModel;
use std::path::PathBuf;

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// A skill Kitling created and delivered to Claude Code and Codex, every copy in sync.
struct DeliveredSkill {
    _root: tempfile::TempDir,
    home: PathBuf,
    library: PathBuf,
    harness: CreateHarness,
    resource_id: ResourceId,
}

/// What a status says needs attention: every record, the Resources, and their names.
fn attention(model: &LibraryStatusReadModel) -> (usize, usize, Vec<String>) {
    (
        model.attention_count,
        model.attention_resource_count,
        model.attention_names.clone(),
    )
}

fn nothing() -> (usize, usize, Vec<String>) {
    (0, 0, Vec::new())
}

impl DeliveredSkill {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let home = root.path().join("home");
        let library = root.path().join("library");
        std::fs::create_dir_all(&library)?;
        std::fs::create_dir_all(home.join(".claude"))?;
        std::fs::create_dir_all(home.join(".codex"))?;
        let harness = CreateHarness::new(&home, &library, &linked_configuration());
        let ExecutionOutcome::Write(WriteOutcome::Mutation {
            update:
                LibraryMutationUpdate::Completed {
                    outcome: MutationOutcome::Resource { resource_id },
                    ..
                },
            ..
        }) = harness.create(skill_input(domain::resource::InvocationPolicy::default()))
        else {
            return Err("create did not complete".into());
        };
        harness.runtime.run_until_idle();
        let skill = Self {
            _root: root,
            home,
            library,
            harness,
            resource_id,
        };
        assert_eq!(
            attention(&skill.status()?),
            nothing(),
            "the delivered copies start in sync"
        );
        Ok(skill)
    }

    /// Saves an eval on the write lane, as the Add eval sheet's Save does. See [`Self::save`].
    fn save_eval(&self) -> Result<Arc<LibraryStatusReadModel>, Box<dyn std::error::Error>> {
        self.save(|resource_id, head| LibraryMutation::SaveEvalSuite {
            resource_id,
            files: vec![
                (
                    "evals/asks/prompt.md".to_owned(),
                    b"Use the instant skill.".to_vec(),
                ),
                (
                    "evals/asks/graders/01.md".to_owned(),
                    b"---\ntype: skill_loaded\nexpect: should-load\n---\n".to_vec(),
                ),
            ],
            expected_head_revision_id: head,
        })
    }

    /// Saves an edit to the skill's instructions, which changes what its copies hold (an eval
    /// is never delivered, so it leaves them byte for byte). See [`Self::save`].
    fn save_edit(&self) -> Result<Arc<LibraryStatusReadModel>, Box<dyn std::error::Error>> {
        self.save(|resource_id, head| LibraryMutation::UpdateResource {
            input: domain::inputs::UpdateResourceInput {
                id: resource_id,
                name: "Instant Skill".into(),
                description: String::new(),
                content: "# Instant Skill\n\nEdited.\n".into(),
                tags: Vec::new(),
                invocation_policy: domain::resource::InvocationPolicy::default(),
            },
            precondition: domain::lineage::Precondition::Head(head),
        })
    }

    /// Runs the change `mutation` builds on the head on the write lane and settles it as a host
    /// does: the delivery the commit implies is queued, not run. Returns the status the commit
    /// published.
    fn save(
        &self,
        mutation: impl FnOnce(ResourceId, domain::identifiers::RevisionId) -> LibraryMutation,
    ) -> Result<Arc<LibraryStatusReadModel>, Box<dyn std::error::Error>> {
        let head = storage::library_store::LibraryStore::open(&self.library)?
            .resource_head(&self.resource_id)?
            .ok_or("the skill has no head")?
            .revision_id;
        let (result_sender, _answer) = async_channel::bounded(1);
        let outcome = self.harness.runtime.execute_scheduled(
            LibraryExecutionClass::SerializedWrite,
            ScheduledLibraryWork::SerializedWrite(SerializedLibraryWrite::Mutation(
                MutationRequest::Library {
                    mutation: mutation(self.resource_id.clone(), head),
                    result_sender,
                    journal_id: None,
                },
            )),
            false,
        );
        let ExecutionOutcome::Write(WriteOutcome::Mutation {
            result_sender,
            update,
            inline_delivery,
            ..
        }) = outcome
        else {
            return Err("the save did not run as a mutation".into());
        };
        let LibraryMutationUpdate::Completed { read_model, .. } = &update else {
            return Err("the save failed".into());
        };
        let read_model = Arc::clone(read_model);
        settle_mutation(
            self.harness.scheduler(),
            &result_sender,
            update,
            inline_delivery,
        );
        Ok(read_model)
    }

    /// The status as a refresh reads it now, without driving any lane.
    fn status(&self) -> Result<LibraryStatusReadModel, Box<dyn std::error::Error>> {
        match self.harness.runtime.execute_direct(
            LibraryCommand::ReadStatus {
                generation: self.harness.coordinator().current_generation()?,
            },
            engine::operation::Actor::app(),
        ) {
            Ok(CommandResult::Completed { read_model, .. }) => Ok(read_model),
            Ok(_) => Err("the status read answered another result".into()),
            Err(failure) => Err(failure.detail.into()),
        }
    }

    /// The names the Library's Needs attention filter lists now.
    fn needing_attention(&self) -> Result<Vec<String>, Box<dyn std::error::Error>> {
        match self.harness.runtime.execute_direct(
            LibraryCommand::ReadResourcePage {
                generation: self.harness.coordinator().current_generation()?,
                request: ResourcePageRequest::new(0, 25, "", None).with_needs_attention(true),
            },
            engine::operation::Actor::app(),
        ) {
            Ok(CommandResult::Page { page, .. }) => {
                Ok(page.entries.into_iter().map(|entry| entry.name).collect())
            }
            Ok(_) => Err("the page read answered another result".into()),
            Err(failure) => Err(failure.detail.into()),
        }
    }

    fn receipt_statuses(
        &self,
    ) -> Result<Vec<domain::installation::InstallationStatus>, Box<dyn std::error::Error>> {
        match self.harness.runtime.execute_direct(
            LibraryCommand::ReadResource {
                generation: self.harness.coordinator().current_generation()?,
                resource_id: self.resource_id.clone(),
            },
            engine::operation::Actor::app(),
        ) {
            Ok(CommandResult::Resource { detail, .. }) => Ok(detail
                .installation_receipts
                .iter()
                .map(|receipt| receipt.status)
                .collect()),
            Ok(_) => Err("the detail read answered another result".into()),
            Err(failure) => Err(failure.detail.into()),
        }
    }
}

/// The user's report: saving an eval for a delivered skill raised "needs a fix", yet Needs
/// attention was empty by the time they opened it, because the queued delivery had already
/// updated the copies.
#[test]
fn saving_an_eval_raises_no_attention_while_its_delivery_waits() -> TestResult {
    no_attention_while_delivery_waits(DeliveredSkill::save_eval)
}

/// The same for any save that does change the copies: an edit to the instructions.
#[test]
fn saving_an_edit_raises_no_attention_while_its_delivery_waits() -> TestResult {
    no_attention_while_delivery_waits(DeliveredSkill::save_edit)
}

fn no_attention_while_delivery_waits(
    save: impl FnOnce(
        &DeliveredSkill,
    ) -> Result<Arc<LibraryStatusReadModel>, Box<dyn std::error::Error>>,
) -> TestResult {
    let skill = DeliveredSkill::new()?;

    let committed = save(&skill)?;

    assert_eq!(
        attention(&committed),
        nothing(),
        "the save's own status: its copies wait for a queued delivery"
    );
    assert_eq!(
        attention(&skill.status()?),
        nothing(),
        "a status read while the delivery is queued"
    );
    assert_eq!(
        skill.needing_attention()?,
        Vec::<String>::new(),
        "Needs attention while the delivery is queued"
    );

    skill.harness.runtime.run_until_idle();
    assert_eq!(attention(&skill.status()?), nothing());
    let statuses = skill.receipt_statuses()?;
    assert!(
        !statuses.is_empty()
            && statuses
                .iter()
                .all(|status| *status == domain::installation::InstallationStatus::InSync),
        "the delivery brought every copy to the new version: {statuses:?}"
    );
    Ok(())
}

/// The other half of the rule: a copy the finished delivery could not update needs attention.
#[cfg(unix)]
#[test]
fn a_copy_still_outdated_after_its_delivery_needs_attention() -> TestResult {
    use std::os::unix::fs::PermissionsExt as _;

    let skill = DeliveredSkill::new()?;
    // Codex's shared copy can't be written, so its delivery fails and the copy stays Outdated.
    let shared = skill.home.join(".agents/skills");
    let copy = shared.join("instant-skill");
    assert!(copy.join("SKILL.md").is_file(), "Codex holds a copy");
    for folder in [&copy, &shared] {
        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o555))?;
    }

    skill.save_edit()?;
    skill.harness.runtime.run_until_idle();
    let status = skill.status();
    let listed = skill.needing_attention();
    for folder in [&shared, &copy] {
        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o755))?;
    }

    let (records, resources, names) = attention(&status?);
    assert!(records >= 1, "the Outdated Codex copy counts");
    assert_eq!((resources, names), (1, vec!["Instant Skill".to_owned()]));
    assert_eq!(listed?, vec!["Instant Skill".to_owned()]);
    Ok(())
}

/// With automatic work paused nothing will update the copies, so they need attention at once.
#[test]
fn a_save_while_automatic_work_is_paused_needs_attention() -> TestResult {
    let skill = DeliveredSkill::new()?;
    skill.harness.scheduler().set_automatic_paused(true);

    let committed = skill.save_edit()?;

    let (records, resources, names) = attention(&committed);
    assert!(records >= 1, "the Outdated copies count");
    assert_eq!((resources, names), (1, vec!["Instant Skill".to_owned()]));
    assert_eq!(skill.needing_attention()?, vec!["Instant Skill".to_owned()]);

    skill.harness.scheduler().set_automatic_paused(false);
    skill.harness.runtime.run_until_idle();
    assert_eq!(attention(&skill.status()?), nothing());
    Ok(())
}
