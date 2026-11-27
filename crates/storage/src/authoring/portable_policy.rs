//! Portable package policy.
//!
//! Portable transfer deliberately excludes machine-local authority. Keeping that policy in one
//! Module makes package validation and projection auditable without pulling journaled publication
//! mechanics into the transfer surface.

use serde_json::Value;

/// Checks a package's version and that it holds no machine-local state, and returns its version.
///
/// Versions 5 and 6 are read. A newer version is refused with
/// [`super::AuthoringError::PackageTooNew`]; an older one is not supported.
pub(super) fn validate_package_state(value: Value) -> Result<(u64, Value), super::AuthoringError> {
    let object = value.as_object().ok_or_else(|| {
        super::AuthoringError::PortableSchema("portable state must contain an object".into())
    })?;
    let version = object
        .get("schemaVersion")
        .and_then(Value::as_u64)
        .ok_or_else(|| {
            super::AuthoringError::PortableSchema(
                "portable state must have an integer schemaVersion".into(),
            )
        })?;
    let current = u64::from(domain::library::CURRENT_PORTABLE_PACKAGE_VERSION);
    if version > current {
        return Err(super::AuthoringError::PackageTooNew { version });
    }
    if version < u64::from(domain::portable_package::PORTABLE_PACKAGE_V5) {
        return Err(super::AuthoringError::PortableSchema(format!(
            "portable package schema version {version} is not supported"
        )));
    }
    validate_state(&value)?;
    Ok((version, value))
}

pub(super) fn validate_state(value: &Value) -> Result<(), super::AuthoringError> {
    let object = value.as_object().ok_or_else(|| {
        super::AuthoringError::PortableSchema("portable state must contain an object".into())
    })?;
    for field in [
        "projects",
        "targets",
        "installations",
        "history",
        "harnesses",
    ] {
        match object.get(field) {
            Some(Value::Array(values)) if values.is_empty() => {}
            Some(Value::Array(_)) => {
                return Err(super::AuthoringError::PortableSchema(format!(
                    "portable state cannot contain machine-local {field}"
                )));
            }
            _ => {
                return Err(super::AuthoringError::PortableSchema(format!(
                    "portable state {field} must be an array"
                )));
            }
        }
    }
    match object.get("ignoredSourcePaths") {
        None => {}
        Some(Value::Array(values)) if values.is_empty() => {}
        Some(Value::Array(_)) => {
            return Err(super::AuthoringError::PortableSchema(
                "portable state cannot contain ignored native source paths".into(),
            ));
        }
        Some(_) => {
            return Err(super::AuthoringError::PortableSchema(
                "portable ignoredSourcePaths must be an array".into(),
            ));
        }
    }
    let resources = object
        .get("resources")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            super::AuthoringError::PortableSchema("portable resources must be an array".into())
        })?;
    for resource in resources {
        let resource = resource.as_object().ok_or_else(|| {
            super::AuthoringError::PortableSchema("portable resources must contain objects".into())
        })?;
        if resource.contains_key("entrypointContent") {
            return Err(super::AuthoringError::PortableSchema(
                "portable resource content must come only from its canonical bundle".into(),
            ));
        }
        match resource.get("sources") {
            Some(Value::Array(sources)) if sources.is_empty() => {}
            Some(Value::Array(_)) => {
                return Err(super::AuthoringError::PortableSchema(
                    "portable resources cannot contain native source links".into(),
                ));
            }
            _ => {
                return Err(super::AuthoringError::PortableSchema(
                    "portable resource sources must be an array".into(),
                ));
            }
        }
    }
    Ok(())
}
