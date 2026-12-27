//! Durable operation transitions and recovery.

use super::*;

#[test]
fn durable_operation_transitions_survive_reopen() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let store = LibraryStore::open(root.path())?;
    let operation = store.begin_operation("op-complete", "update-resource", 7, "{}")?;
    assert_eq!(operation.state, OperationLedgerState::Planned);
    store.update_operation("op-complete", OperationLedgerState::Applying, None)?;
    store.update_operation("op-complete", OperationLedgerState::TargetWritten, None)?;
    store.update_operation("op-complete", OperationLedgerState::ReceiptRecorded, None)?;
    let completed = store.update_operation("op-complete", OperationLedgerState::Complete, None)?;
    assert_eq!(completed.state, OperationLedgerState::Complete);
    drop(store);

    let reopened = LibraryStore::open(root.path())?;
    let persisted = reopened
        .operation("op-complete")?
        .ok_or("missing operation")?;
    assert_eq!(persisted.state, OperationLedgerState::Complete);
    assert_eq!(persisted.generation, 7);
    Ok(())
}

#[test]
fn recovery_is_idempotent_for_every_open_commit_phase() -> Result<(), Box<dyn std::error::Error>> {
    use OperationLedgerState::{Applying, ReceiptRecorded, TargetWritten};
    let phases: [(&str, &[OperationLedgerState]); 3] = [
        ("op-applying", &[Applying]),
        ("op-target-written", &[Applying, TargetWritten]),
        (
            "op-receipt-recorded",
            &[Applying, TargetWritten, ReceiptRecorded],
        ),
    ];
    let root = tempdir()?;
    let store = LibraryStore::open(root.path())?;
    for (operation_id, transitions) in phases {
        store.begin_operation(operation_id, "update-resource", 3, "{\"target\":\"x\"}")?;
        for state in transitions {
            store.update_operation(operation_id, *state, None)?;
        }
    }
    drop(store);

    let mut reopened = LibraryStore::open(root.path())?;
    let recovered = reopened.recover_operations()?;
    assert_eq!(recovered.len(), phases.len());
    assert!(recovered.iter().all(|operation| {
        operation.state == OperationLedgerState::RecoveryRequired && operation.error.is_some()
    }));
    let model = reopened.read_model(&AwaitedDelivery::Nothing, None)?;
    assert_eq!(model.attention_count, phases.len());
    let mut recovery_ids = model
        .recovery_operations
        .iter()
        .map(|operation| operation.operation_id.as_str())
        .collect::<Vec<_>>();
    recovery_ids.sort_unstable();
    let mut expected_ids = phases.map(|(operation_id, _)| operation_id);
    expected_ids.sort_unstable();
    assert_eq!(recovery_ids, expected_ids);
    assert!(
        model
            .recovery_operations
            .iter()
            .all(|operation| operation.kind == "update-resource")
    );
    let completed = reopened.update_operation("op-applying", OperationLedgerState::Complete, None);
    assert!(
        matches!(&completed, Err(LibraryError::Invalid(message))
            if message == "invalid durable operation transition recovery-required -> complete"),
        "{completed:?}"
    );

    let recovered_again = reopened.recover_operations()?;
    assert_eq!(recovered_again.len(), phases.len());
    assert!(
        recovered_again
            .iter()
            .all(|operation| operation.state == OperationLedgerState::RecoveryRequired)
    );
    for operation in recovered {
        let resolved = reopened.resolve_recovery(
            &operation.operation_id,
            OperationLedgerState::Failed,
            Some("target inspection found an ambiguous swap"),
        )?;
        assert_eq!(resolved.state, OperationLedgerState::Failed);
    }
    let model = reopened.read_model(&AwaitedDelivery::Nothing, None)?;
    assert_eq!(model.attention_count, 0);
    assert!(model.recovery_operations.is_empty());
    assert!(reopened.recover_operations()?.is_empty());
    Ok(())
}

#[test]
fn out_of_range_operation_generation_is_rejected_instead_of_saturated()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let store = LibraryStore::open(root.path())?;
    let error = store
        .begin_operation("op-overflow", "update-resource", u64::MAX, "{}")
        .err()
        .ok_or("an out-of-range generation was saturated")?;
    assert!(
        matches!(&error, LibraryError::Invalid(message)
            if message.contains("generation") && message.contains("exceeds")),
        "{error}"
    );
    assert!(store.operation("op-overflow")?.is_none());
    Ok(())
}

#[test]
fn failure_state_is_owned_by_the_last_durable_checkpoint() -> Result<(), Box<dyn std::error::Error>>
{
    let root = tempdir()?;
    let store = LibraryStore::open(root.path())?;

    store.begin_operation("before-commit", "update-resource", 1, "{}")?;
    store.update_operation("before-commit", OperationLedgerState::Applying, None)?;
    let failed = store
        .fail_operation("before-commit", "validation failed")?
        .ok_or("missing failure transition")?;
    assert_eq!(failed.state, OperationLedgerState::Failed);
    assert!(
        store
            .fail_operation("before-commit", "already terminal")?
            .is_none()
    );

    store.begin_operation("after-commit", "install", 2, "{}")?;
    store.update_operation("after-commit", OperationLedgerState::Applying, None)?;
    store.update_operation("after-commit", OperationLedgerState::TargetWritten, None)?;
    let recoverable = store
        .fail_operation("after-commit", "receipt write failed")?
        .ok_or("missing recovery transition")?;
    assert_eq!(recoverable.state, OperationLedgerState::RecoveryRequired);
    Ok(())
}

#[test]
fn begin_operation_as_records_the_named_actor_and_rejects_malformed_actors()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let store = LibraryStore::open(root.path())?;
    assert_eq!(
        store.begin_operation("app-op", "install", 1, "{}")?.actor,
        "app"
    );
    assert_eq!(
        store
            .begin_operation_as("cli-op", "install", 1, "{}", "cli:kit")?
            .actor,
        "cli:kit"
    );
    assert_eq!(
        store.operation("cli-op")?.ok_or("missing operation")?.actor,
        "cli:kit"
    );
    assert_eq!(
        store
            .begin_operation_as("agent-op", "install", 1, "{}", "agent:codex")?
            .actor,
        "agent:codex"
    );
    for invalid in ["", "cli:", "robot:x", "agent: "] {
        let begun = store
            .begin_operation_as("bad-op", "install", 1, "{}", invalid)
            .map(drop);
        let refused =
            format!("operation actor {invalid:?} must be app, cli:<name>, or agent:<name>");
        assert!(
            matches!(&begun, Err(LibraryError::Invalid(message)) if *message == refused),
            "{begun:?}"
        );
    }
    assert!(store.operation("bad-op")?.is_none());
    Ok(())
}

#[test]
fn operations_in_one_state_are_found_through_the_state_index()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let store = LibraryStore::open(root.path())?;
    let plan = store
        .connection
        .prepare(&format!(
            "EXPLAIN QUERY PLAN {}",
            crate::library_store::operations::operations_query(true)
        ))?
        .query_map(params!["recovery-required", 10], |row| {
            row.get::<_, String>(3)
        })?
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(
        plan.first().map(String::as_str),
        Some("SEARCH operations USING INDEX operations_state_idx (state=?)"),
        "{plan:?}"
    );
    Ok(())
}

#[test]
fn the_sweep_fails_a_row_that_never_started() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let mut store = LibraryStore::open(root.path())?;
    store.begin_operation("op-planned", "install", 1, "{}")?;
    assert!(store.recover_operations()?.is_empty());
    assert_eq!(
        store.operation("op-planned")?.ok_or("missing")?.state,
        OperationLedgerState::Failed
    );
    Ok(())
}

#[test]
fn the_read_model_lists_running_operations_with_their_actor()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let mut store = LibraryStore::open(root.path())?;
    store.begin_operation_as("op-running", "install", 1, "{}", "agent:claude-code")?;
    store.update_operation("op-running", OperationLedgerState::Applying, None)?;
    store.begin_operation("op-done", "update-resource", 1, "{}")?;
    for state in [
        OperationLedgerState::Applying,
        OperationLedgerState::TargetWritten,
        OperationLedgerState::ReceiptRecorded,
        OperationLedgerState::Complete,
    ] {
        store.update_operation("op-done", state, None)?;
    }
    let running = store
        .read_model(&AwaitedDelivery::Nothing, None)?
        .running_operations;
    assert_eq!(running.len(), 1, "{running:?}");
    assert_eq!(
        (running[0].kind.as_str(), running[0].actor.as_str()),
        ("install", "agent:claude-code")
    );
    assert!(running[0].started_at.ends_with('Z'), "{running:?}");
    Ok(())
}
