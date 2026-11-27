//! Durable operation ledger rows: admission, phase transitions, and interrupted-operation recovery.

use super::file_approvals::now_ms;
use super::timestamps::row_timestamp;
use super::{
    DEFAULT_OPERATION_ACTOR, LibraryStore, MAX_OPERATION_RECORDS, OperationLedgerState,
    OperationRecord, RecoveryOperationSummary, sqlite_error, sqlite_integer, usize_from_i64,
};
use crate::LibraryError;
use rusqlite::OptionalExtension as _;
use rusqlite::{Connection, Row, TransactionBehavior, params};

impl LibraryStore {
    /// Starts a durable operation record before any canonical or native bytes are changed.
    ///
    /// The caller supplies a process-generated identity so a restarted process cannot reuse an
    /// earlier operation's row. The metadata is intentionally opaque to storage but bounded by
    /// the caller's command model.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the record cannot be inserted.
    #[cfg(any(test, feature = "test-support"))]
    pub fn begin_operation(
        &self,
        operation_id: &str,
        kind: &str,
        generation: u64,
        details_json: &str,
    ) -> Result<OperationRecord, LibraryError> {
        self.begin_operation_as(
            operation_id,
            kind,
            generation,
            details_json,
            DEFAULT_OPERATION_ACTOR,
        )
    }

    /// Starts a durable operation record attributed to `actor`.
    ///
    /// `actor` is `app`, `cli:<name>`, or `agent:<name>`.
    ///
    /// # Errors
    ///
    /// Returns a validation error for a malformed actor, or a storage error when the record
    /// cannot be inserted.
    pub fn begin_operation_as(
        &self,
        operation_id: &str,
        kind: &str,
        generation: u64,
        details_json: &str,
        actor: &str,
    ) -> Result<OperationRecord, LibraryError> {
        validate_operation_actor(actor)?;
        if operation_id.trim().is_empty() || kind.trim().is_empty() {
            return Err(LibraryError::Invalid(
                "durable operation identity and kind must not be empty".into(),
            ));
        }
        let generation = sqlite_integer(generation, "durable operation generation")?;
        let timestamp = now_ms();
        self.connection
            .execute(
                "INSERT INTO operations
                 (operation_id, kind, generation, state, details_json, error, created_at_ms,
                  updated_at_ms, actor)
                 VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6, ?6, ?7)",
                params![
                    operation_id,
                    kind,
                    generation,
                    OperationLedgerState::Planned.wire_name(),
                    details_json,
                    timestamp,
                    actor,
                ],
            )
            .map_err(|source| sqlite_error("begin durable operation", source))?;
        self.operation(operation_id)?.ok_or_else(|| {
            LibraryError::Invalid("durable operation disappeared after insertion".into())
        })
    }

    /// Advances a durable operation through an allowed lifecycle transition.
    ///
    /// A transition is rejected when it would skip a commit boundary. Recovery-required records
    /// are deliberately not advanced by this method; an explicit recovery workflow must decide
    /// whether the native target is safe to restore or preserve.
    ///
    /// # Errors
    ///
    /// Returns a storage or lifecycle validation error when the operation cannot be updated.
    pub fn update_operation(
        &self,
        operation_id: &str,
        state: OperationLedgerState,
        error: Option<&str>,
    ) -> Result<OperationRecord, LibraryError> {
        let current = self.operation(operation_id)?.ok_or_else(|| {
            LibraryError::Invalid(format!("durable operation {operation_id} was not found"))
        })?;
        if !valid_operation_transition(current.state, state) {
            return Err(LibraryError::Invalid(format!(
                "invalid durable operation transition {} -> {}",
                current.state.as_wire(),
                state.as_wire()
            )));
        }
        let timestamp = now_ms();
        self.connection
            .execute(
                "UPDATE operations
                 SET state = ?2, error = ?3, updated_at_ms = ?4
                 WHERE operation_id = ?1",
                params![operation_id, state.as_wire(), error, timestamp],
            )
            .map_err(|source| sqlite_error("update durable operation", source))?;
        self.operation(operation_id)?.ok_or_else(|| {
            LibraryError::Invalid("durable operation disappeared after update".into())
        })
    }

    /// Records a mutation failure using the last durable checkpoint to select its safe state.
    ///
    /// Before an external commit the failure is terminal. After an external commit it requires
    /// recovery inspection because filesystem and metadata authority may disagree. Returns
    /// `None` when the operation is missing or already terminal or awaiting recovery.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the current record cannot be read or advanced.
    pub fn fail_operation(
        &self,
        operation_id: &str,
        error: &str,
    ) -> Result<Option<OperationRecord>, LibraryError> {
        let Some(record) = self.operation(operation_id)? else {
            return Ok(None);
        };
        let next = match record.state {
            OperationLedgerState::Planned | OperationLedgerState::Applying => {
                OperationLedgerState::Failed
            }
            OperationLedgerState::TargetWritten | OperationLedgerState::ReceiptRecorded => {
                OperationLedgerState::RecoveryRequired
            }
            OperationLedgerState::RecoveryRequired
            | OperationLedgerState::Complete
            | OperationLedgerState::Failed
            | OperationLedgerState::Cancelled => return Ok(None),
        };
        self.update_operation(operation_id, next, Some(error))
            .map(Some)
    }

    /// Reads one durable operation record.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the record cannot be decoded.
    pub fn operation(&self, operation_id: &str) -> Result<Option<OperationRecord>, LibraryError> {
        self.connection
            .query_row(
                "SELECT operation_id, kind, generation, state, details_json, error, created_at_ms,
                        updated_at_ms, actor
                 FROM operations WHERE operation_id = ?1",
                params![operation_id],
                operation_from_row,
            )
            .optional()
            .map_err(|source| sqlite_error("read durable operation", source))
    }

    /// Marks interrupted open operations as requiring explicit recovery and returns them.
    ///
    /// This method never guesses whether a target swap or receipt publication succeeded. It
    /// converts only non-terminal records to `recovery-required`; the later recovery workflow is
    /// responsible for inspecting journals, target bytes, and receipts.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the reconciliation transaction or records cannot be read.
    pub fn recover_operations(&mut self) -> Result<Vec<OperationRecord>, LibraryError> {
        let timestamp = now_ms();
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|source| sqlite_error("begin durable operation recovery", source))?;
        // Every open state leaves through the lifecycle table: to review where it allows that,
        // otherwise (a row still `planned`, before any effect) to failed.
        for open in [
            OperationLedgerState::Planned,
            OperationLedgerState::Applying,
            OperationLedgerState::TargetWritten,
            OperationLedgerState::ReceiptRecorded,
        ] {
            let next = if valid_operation_transition(open, OperationLedgerState::RecoveryRequired) {
                OperationLedgerState::RecoveryRequired
            } else if valid_operation_transition(open, OperationLedgerState::Failed) {
                OperationLedgerState::Failed
            } else {
                continue;
            };
            transaction
                .execute(
                    "UPDATE operations
                     SET state = ?1,
                         error = COALESCE(error, ?2),
                         updated_at_ms = ?3
                     WHERE state = ?4",
                    params![
                        next.as_wire(),
                        "operation was interrupted before durable completion",
                        timestamp,
                        open.as_wire(),
                    ],
                )
                .map_err(|source| sqlite_error("mark interrupted operations", source))?;
        }
        transaction
            .commit()
            .map_err(|source| sqlite_error("commit durable operation recovery", source))?;
        self.operations(Some(OperationLedgerState::RecoveryRequired))
    }

    /// Resolves one interrupted operation after an explicit recovery workflow has inspected its
    /// journal, target bytes, and receipt state.
    ///
    /// Recovery is intentionally separate from [`Self::update_operation`]. This prevents a
    /// normal mutation path from treating an interrupted operation as complete without first
    /// proving the external filesystem and metadata outcome. `Complete` is valid here only for a
    /// caller that has performed that verification; startup recovery never selects it.
    ///
    /// # Errors
    ///
    /// Returns a storage or lifecycle validation error when the operation is not awaiting
    /// recovery or the requested resolution is not terminal.
    pub fn resolve_recovery(
        &self,
        operation_id: &str,
        state: OperationLedgerState,
        error: Option<&str>,
    ) -> Result<OperationRecord, LibraryError> {
        let current = self.operation(operation_id)?.ok_or_else(|| {
            LibraryError::Invalid(format!("durable operation {operation_id} was not found"))
        })?;
        if current.state != OperationLedgerState::RecoveryRequired
            || !matches!(
                state,
                OperationLedgerState::Complete
                    | OperationLedgerState::Failed
                    | OperationLedgerState::Cancelled
            )
        {
            return Err(LibraryError::Invalid(format!(
                "durable operation {operation_id} requires explicit recovery resolution"
            )));
        }
        let timestamp = now_ms();
        self.connection
            .execute(
                "UPDATE operations
                 SET state = ?2, error = ?3, updated_at_ms = ?4
                 WHERE operation_id = ?1",
                params![operation_id, state.as_wire(), error, timestamp],
            )
            .map_err(|source| sqlite_error("resolve durable operation recovery", source))?;
        self.operation(operation_id)?.ok_or_else(|| {
            LibraryError::Invalid("durable operation disappeared after recovery resolution".into())
        })
    }

    /// Counts `kind` operations other than `operation_id` whose details name `resource_id`.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the ledger cannot be read.
    pub fn other_operations_naming_resource(
        &self,
        kind: &str,
        operation_id: &str,
        resource_id: &str,
    ) -> Result<usize, LibraryError> {
        let count = self
            .connection
            .query_row(
                "SELECT COUNT(*) FROM operations
                 WHERE kind = ?1 AND operation_id <> ?2
                   AND json_valid(details_json)
                   AND json_extract(details_json, '$.resourceId') = ?3",
                params![kind, operation_id, resource_id],
                |row| row.get::<_, i64>(0),
            )
            .map_err(|source| sqlite_error("count operations naming a resource", source))?;
        usize_from_i64(count, "operations naming a resource")
    }

    /// Lists recent durable operation records, optionally filtered by state.
    ///
    /// # Errors
    ///
    /// Returns a storage error when records cannot be decoded.
    pub fn operations(
        &self,
        state: Option<OperationLedgerState>,
    ) -> Result<Vec<OperationRecord>, LibraryError> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT operation_id, kind, generation, state, details_json, error, created_at_ms,
                        updated_at_ms, actor
                 FROM operations
                 WHERE (?1 IS NULL OR state = ?1)
                 ORDER BY updated_at_ms DESC, operation_id DESC
                 LIMIT ?2",
            )
            .map_err(|source| sqlite_error("prepare durable operation list", source))?;
        let records = statement
            .query_map(
                params![
                    state.map(OperationLedgerState::as_wire),
                    MAX_OPERATION_RECORDS
                ],
                operation_from_row,
            )
            .map_err(|source| sqlite_error("query durable operation list", source))?
            .map(|record| {
                record.map_err(|source| sqlite_error("decode durable operation list", source))
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(records)
    }
}

impl From<OperationRecord> for RecoveryOperationSummary {
    fn from(operation: OperationRecord) -> Self {
        Self {
            operation_id: operation.operation_id,
            kind: operation.kind,
            error: operation.error,
            updated_at: operation.updated_at,
        }
    }
}

/// Up to `limit` durable operations that started and have not reached a terminal state
/// (planned, applying, or written but not yet closed), newest first.
pub(super) fn running_operations(
    connection: &Connection,
    limit: usize,
) -> Result<Vec<engine::read_models::RunningOperationSummary>, LibraryError> {
    let running = [
        OperationLedgerState::Planned,
        OperationLedgerState::Applying,
        OperationLedgerState::TargetWritten,
        OperationLedgerState::ReceiptRecorded,
    ];
    let mut statement = connection
        .prepare_cached(
            "SELECT kind, actor, created_at_ms FROM operations
             WHERE state IN (?1, ?2, ?3, ?4)
             ORDER BY created_at_ms DESC, operation_id DESC
             LIMIT ?5",
        )
        .map_err(|source| sqlite_error("prepare running operation list", source))?;
    let rows = statement
        .query_map(
            params![
                running[0].as_wire(),
                running[1].as_wire(),
                running[2].as_wire(),
                running[3].as_wire(),
                i64::try_from(limit).unwrap_or(i64::MAX)
            ],
            |row| {
                Ok(engine::read_models::RunningOperationSummary {
                    kind: row.get(0)?,
                    actor: row.get(1)?,
                    started_at: row_timestamp(row, 2)?,
                })
            },
        )
        .map_err(|source| sqlite_error("query running operation list", source))?;
    rows.map(|row| row.map_err(|source| sqlite_error("decode running operation list", source)))
        .collect()
}

pub(super) fn operation_count(
    connection: &Connection,
    state: OperationLedgerState,
) -> Result<usize, LibraryError> {
    let count = connection
        .query_row(
            "SELECT COUNT(*) FROM operations WHERE state = ?1",
            params![state.as_wire()],
            |row| row.get::<_, i64>(0),
        )
        .map_err(|source| sqlite_error("count durable operations", source))?;
    usize_from_i64(count, "durable operation count")
}

fn operation_from_row(row: &Row<'_>) -> rusqlite::Result<OperationRecord> {
    let state_wire = row.get::<_, String>(3)?;
    let state = OperationLedgerState::from_wire(&state_wire).ok_or_else(|| {
        rusqlite::Error::FromSqlConversionFailure(
            3,
            rusqlite::types::Type::Text,
            format!("unsupported durable operation state {state_wire}").into(),
        )
    })?;
    let generation = u64::try_from(row.get::<_, i64>(2)?).map_err(|_| {
        rusqlite::Error::FromSqlConversionFailure(
            2,
            rusqlite::types::Type::Integer,
            "durable operation generation is negative".into(),
        )
    })?;
    Ok(OperationRecord {
        operation_id: row.get(0)?,
        kind: row.get(1)?,
        generation,
        state,
        details_json: row.get(4)?,
        error: row.get(5)?,
        created_at: row_timestamp(row, 6)?,
        updated_at: row_timestamp(row, 7)?,
        actor: row.get(8)?,
    })
}

const MAX_OPERATION_ACTOR_BYTES: usize = 256;

fn validate_operation_actor(actor: &str) -> Result<(), LibraryError> {
    let named = |prefix: &str| {
        actor
            .strip_prefix(prefix)
            .is_some_and(|name| !name.trim().is_empty())
    };
    let valid = actor.len() <= MAX_OPERATION_ACTOR_BYTES
        && !actor.chars().any(char::is_control)
        && (actor == DEFAULT_OPERATION_ACTOR || named("cli:") || named("agent:"));
    if valid {
        Ok(())
    } else {
        Err(LibraryError::Invalid(format!(
            "operation actor {actor:?} must be app, cli:<name>, or agent:<name>"
        )))
    }
}

const fn valid_operation_transition(
    current: OperationLedgerState,
    next: OperationLedgerState,
) -> bool {
    matches!(
        (current, next),
        (
            OperationLedgerState::Planned,
            OperationLedgerState::Applying
                | OperationLedgerState::Failed
                | OperationLedgerState::Cancelled
        ) | (
            OperationLedgerState::Applying,
            OperationLedgerState::TargetWritten
                | OperationLedgerState::Failed
                | OperationLedgerState::Cancelled
                | OperationLedgerState::RecoveryRequired
        ) | (
            OperationLedgerState::TargetWritten,
            OperationLedgerState::ReceiptRecorded
                | OperationLedgerState::Failed
                | OperationLedgerState::RecoveryRequired
        ) | (
            OperationLedgerState::ReceiptRecorded,
            OperationLedgerState::Complete | OperationLedgerState::RecoveryRequired
        )
    )
}
