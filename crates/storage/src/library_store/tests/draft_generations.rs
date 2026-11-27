//! Resource draft generations and restart recovery.

use super::*;

#[test]
fn resource_drafts_gate_generations_and_recover_after_restart()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let resource =
        create_test_resource(root.path(), skill_input("Draft recovery", "# Original\n"))?;
    let draft_id = DraftId::try_new("draft:recovery")?;
    let mut store = LibraryStore::open(root.path())?;
    let first = test_resource_draft(
        &resource,
        &draft_id,
        1,
        "# First draft\n",
        "2026-08-23T10:00:00Z",
    )?;
    let first = first.with_invocation_policy(domain::resource::InvocationPolicy {
        allow_model_invocation: true,
        user: domain::resource::InvocationSetting::Allow,
    });
    assert_eq!(
        store.persist_resource_draft(&first)?,
        ResourceDraftWriteOutcome::Persisted {
            generation: DraftGeneration::try_new(1)?,
        }
    );

    assert_eq!(
        store.read_resource_draft(&ResourceId::try_new(resource.id.clone())?)?,
        Some(first.clone())
    );

    let reused_generation = test_resource_draft(
        &resource,
        &draft_id,
        1,
        "# Must not replace first draft\n",
        "2026-08-23T10:00:01Z",
    )?;
    assert_eq!(
        store.persist_resource_draft(&reused_generation)?,
        ResourceDraftWriteOutcome::AlreadyCurrent {
            generation: DraftGeneration::try_new(1)?,
        }
    );
    assert_eq!(
        store
            .read_resource_draft(&ResourceId::try_new(resource.id.clone())?)?
            .as_ref()
            .map(ResourceDraft::content),
        Some("# First draft\n")
    );

    let newest = test_resource_draft(
        &resource,
        &draft_id,
        3,
        "# Newest draft\n",
        "2026-08-23T10:00:03Z",
    )?;
    assert_eq!(
        store.persist_resource_draft(&newest)?,
        ResourceDraftWriteOutcome::Persisted {
            generation: DraftGeneration::try_new(3)?,
        }
    );
    let stale = test_resource_draft(
        &resource,
        &draft_id,
        2,
        "# Stale draft\n",
        "2026-08-23T10:00:02Z",
    )?;
    assert_eq!(
        store.persist_resource_draft(&stale)?,
        ResourceDraftWriteOutcome::IgnoredStale {
            attempted_generation: DraftGeneration::try_new(2)?,
            persisted_generation: DraftGeneration::try_new(3)?,
        }
    );
    drop(store);

    let mut reopened = LibraryStore::open(root.path())?;
    let recovered = reopened
        .read_resource_draft(&ResourceId::try_new(resource.id.clone())?)?
        .ok_or("draft was not recovered after restart")?;
    assert_eq!(recovered, newest);
    assert!(reopened.clear_resource_draft(&draft_id)?);
    assert!(!reopened.clear_resource_draft(&draft_id)?);
    assert!(
        reopened
            .read_resource_draft(&ResourceId::try_new(resource.id.clone())?)?
            .is_none()
    );
    Ok(())
}
