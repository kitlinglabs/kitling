//! Operation identity, generation, and cancellation types.

use std::sync::atomic::Ordering;

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use crate::ids::{Generation, OperationId};

/// The terminal state of an admitted operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OperationStatus {
    /// The backend acknowledged cancellation before completing the operation.
    Cancelled,
    /// The operation completed and published a current-generation result.
    Completed,
    /// The operation completed, but its result was superseded by a newer generation.
    Stale,
    /// The backend returned an error.
    Failed,
}

/// A cancellation token passed to backend implementations.
#[derive(Clone, Debug)]
pub struct CancellationToken(Arc<AtomicBool>);

/// Context supplied to a backend for one admitted operation.
#[derive(Clone, Debug)]
pub struct OperationContext {
    pub(crate) id: OperationId,
    pub(crate) ledger_id: String,
    pub(crate) generation: Generation,
    pub(crate) cancellation: CancellationToken,
    pub(crate) actor: Actor,
}

/// Who asked for an operation, recorded on every durable ledger row it writes.
///
/// The wire form is `app`, `cli:<name>`, or `agent:<name>`. Names are non-blank, free of control
/// characters, and the whole value is at most [`Actor::MAX_BYTES`] bytes. The default is the app.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct Actor(String);

/// The kind of an [`Actor`], ordered by privilege: an agent below the command line below the
/// app.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum ActorKind {
    /// `agent:<name>`.
    Agent,
    /// `cli:<name>`.
    Cli,
    /// The desktop app.
    App,
}

/// An actor value that is not `app`, `cli:<name>`, or `agent:<name>`.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[error("actor must be app, cli:<name>, or agent:<name>, got {value:?}")]
pub struct ActorError {
    value: String,
}

impl Actor {
    /// Maximum UTF-8 bytes of the wire form, matching the ledger column bound.
    pub const MAX_BYTES: usize = 256;

    /// The desktop app itself.
    #[must_use]
    pub fn app() -> Self {
        Self("app".to_owned())
    }

    /// A command-line caller identified by `name`.
    ///
    /// # Errors
    ///
    /// Returns [`ActorError`] when the name is blank, contains control characters, or is too long.
    pub fn cli(name: &str) -> Result<Self, ActorError> {
        Self::parse(&format!("cli:{name}"))
    }

    /// An agent caller identified by `name`.
    ///
    /// # Errors
    ///
    /// Returns [`ActorError`] when the name is blank, contains control characters, or is too long.
    pub fn agent(name: &str) -> Result<Self, ActorError> {
        Self::parse(&format!("agent:{name}"))
    }

    /// Parses the wire form.
    ///
    /// # Errors
    ///
    /// Returns [`ActorError`] when the value is not a valid actor.
    pub fn parse(value: &str) -> Result<Self, ActorError> {
        let named = |prefix: &str| {
            value
                .strip_prefix(prefix)
                .is_some_and(|name| !name.trim().is_empty())
        };
        let valid = value.len() <= Self::MAX_BYTES
            && !value.chars().any(char::is_control)
            && (value == "app" || named("cli:") || named("agent:"));
        if valid {
            Ok(Self(value.to_owned()))
        } else {
            Err(ActorError {
                value: value.chars().take(64).collect(),
            })
        }
    }

    /// Which kind of caller this is.
    #[must_use]
    pub fn kind(&self) -> ActorKind {
        if self.0 == "app" {
            ActorKind::App
        } else if self.0.starts_with("cli:") {
            ActorKind::Cli
        } else {
            // Only `agent:<name>` is left after validation; an agent is also the least
            // privileged, so this can never grant more.
            ActorKind::Agent
        }
    }

    /// Returns the wire form recorded by the operation ledger.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Default for Actor {
    fn default() -> Self {
        Self::app()
    }
}

impl std::fmt::Display for Actor {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl CancellationToken {
    pub(crate) fn new() -> Self {
        Self(std::sync::Arc::new(std::sync::atomic::AtomicBool::new(
            false,
        )))
    }

    /// Requests cancellation. The backend decides where it is safe to stop.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    /// Returns whether cancellation has been requested.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

impl OperationContext {
    /// Returns the operation identity.
    #[must_use]
    pub const fn operation_id(&self) -> OperationId {
        self.id
    }

    /// Returns the durable operation identity used by the library store.
    #[must_use]
    pub fn ledger_id(&self) -> &str {
        &self.ledger_id
    }

    /// Returns the generation observed at admission.
    #[must_use]
    pub const fn generation(&self) -> Generation {
        self.generation
    }

    /// Returns whether the caller requested cancellation.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancellation.is_cancelled()
    }

    /// Returns who asked for this operation.
    #[must_use]
    pub const fn actor(&self) -> &Actor {
        &self.actor
    }

    /// One step of this operation that writes its own durable ledger row: the same identity,
    /// generation, cancellation and actor, with a new ledger identity.
    #[must_use]
    pub fn ledger_step(&self) -> Self {
        Self {
            ledger_id: uuid::Uuid::new_v4().to_string(),
            ..self.clone()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Actor, ActorKind};

    #[test]
    fn actors_accept_only_the_ledger_wire_forms() {
        assert_eq!(Actor::default().as_str(), "app");
        assert_eq!(
            Actor::cli("kitling").map(|actor| actor.to_string()),
            Ok("cli:kitling".to_owned())
        );
        assert_eq!(
            Actor::parse("agent:codex").map(|actor| actor.to_string()),
            Ok("agent:codex".to_owned())
        );
        for invalid in ["", "cli:", "agent: ", "robot:x", "cli:a\nb"] {
            assert!(Actor::parse(invalid).is_err(), "{invalid:?}");
        }
        assert!(Actor::agent(&"x".repeat(Actor::MAX_BYTES)).is_err());
    }

    #[test]
    fn actor_kinds_follow_the_prefix_and_rank_by_privilege() -> Result<(), super::ActorError> {
        assert_eq!(Actor::app().kind(), ActorKind::App);
        assert_eq!(Actor::parse("cli:agent:x")?.kind(), ActorKind::Cli);
        assert_eq!(Actor::parse("agent:cli:x")?.kind(), ActorKind::Agent);
        assert!(ActorKind::Agent < ActorKind::Cli && ActorKind::Cli < ActorKind::App);
        Ok(())
    }
}
