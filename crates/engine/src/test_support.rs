//! Shared test fixtures for engine unit tests.

/// Parses a test literal into a validated identifier, panicking on an invalid fixture.
pub fn test_id<T>(value: impl Into<String>) -> T
where
    T: TryFrom<String, Error = domain::errors::ValidationError>,
{
    T::try_from(value.into()).unwrap_or_else(|error| panic!("invalid test identifier: {error}"))
}

/// Builds a head-and-bundle precondition from test literals.
pub fn test_precondition(head: &str, bundle_digest: &str) -> domain::lineage::Precondition {
    domain::lineage::Precondition::HeadAndBundle {
        head: test_id(head),
        bundle_digest: test_id(bundle_digest),
    }
}

/// Builds an admitted-operation context whose cancellation the test controls.
pub fn test_operation() -> crate::operation::OperationContext {
    crate::operation::OperationContext {
        id: crate::ids::OperationId(1),
        ledger_id: "test-ledger".to_owned(),
        generation: crate::ids::Generation(0),
        cancellation: crate::operation::CancellationToken::new(),
        actor: crate::operation::Actor::app(),
    }
}
