//! Helpers shared by the runtime's unit tests.

pub fn test_id<T>(value: impl Into<String>) -> T
where
    T: TryFrom<String, Error = domain::errors::ValidationError>,
{
    T::try_from(value.into()).unwrap_or_else(|error| panic!("invalid test identifier: {error}"))
}
