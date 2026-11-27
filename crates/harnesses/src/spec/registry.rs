//! The runtime set of Harness specs one process knows.
//!
//! A [`HarnessRegistry`] holds the five embedded built-in specs followed by any validated user
//! specs loaded from a directory of `*.toml` files. The composition root builds it once with
//! [`HarnessRegistry::load`] and [`install`](HarnessRegistry::install)s it before resolving a
//! [`HarnessEnvironment`](crate::inventory::HarnessEnvironment); every per-Harness decision then reads the
//! installed registry. Without an install the process uses the built-ins only.
//!
//! A Harness id the registry does not know (for example a newer client's built-in carried in a
//! portable package) resolves to an inert spec: it has no roots, targets, or supported kinds, so
//! it is never detected, delivered to, or scanned, while its id is preserved end to end.

use std::path::Path;
use std::sync::{LazyLock, OnceLock};

use domain::harness::HarnessId;

use super::{HarnessSpec, SpecError, UserSpecs, load_user_specs};

/// One known Harness and its validated spec.
#[derive(Debug)]
struct Entry {
    harness: HarnessId,
    spec: HarnessSpec,
}

/// Built-in specs plus validated user specs, in stable order.
#[derive(Debug)]
pub struct HarnessRegistry {
    entries: Vec<Entry>,
    rejected: Vec<SpecError>,
}

static BUILT_IN: LazyLock<HarnessRegistry> = LazyLock::new(HarnessRegistry::built_in_only);

static INSTALLED: OnceLock<&'static HarnessRegistry> = OnceLock::new();

static UNKNOWN: LazyLock<HarnessSpec> = LazyLock::new(|| {
    toml::from_str(UNKNOWN_SPEC).unwrap_or_else(|error| panic!("inert harness spec: {error}"))
});

/// The inert spec used for a Harness id without a registered spec.
const UNKNOWN_SPEC: &str = r#"
id = "unknown"
name = "Unknown Harness"
kinds = []

[user]
discover = []
watch = []
default_layout = "none"
targets = []

[project]
config_dirs = []
removal_roots = []
layouts = []

[layouts.none]
"#;

impl HarnessRegistry {
    /// The registry of embedded built-in specs.
    #[must_use]
    pub fn built_in() -> &'static Self {
        &BUILT_IN
    }

    /// Built-in specs plus every valid user spec in `user_dir`.
    ///
    /// A missing directory contributes nothing. Invalid, unreadable, duplicated, or
    /// built-in-shadowing files are skipped and reported by [`Self::rejected`]; loading never
    /// fails, so one bad file cannot keep Kitling from starting.
    #[must_use]
    pub fn load(user_dir: &Path) -> Self {
        let UserSpecs { specs, rejected } = load_user_specs(user_dir);
        Self::with_user_specs(specs, rejected)
    }

    /// An owned registry of the embedded built-in specs, for a process without user specs.
    #[must_use]
    pub fn built_in_only() -> Self {
        Self::with_user_specs(Vec::new(), Vec::new())
    }

    /// Built-in specs plus already-validated user specs.
    ///
    /// Specs whose id is not a `custom:` Harness id are moved to [`Self::rejected`].
    fn with_user_specs(specs: Vec<HarnessSpec>, mut rejected: Vec<SpecError>) -> Self {
        let mut entries = super::parse_builtin_specs()
            .into_iter()
            .map(|(harness, spec)| Entry { harness, spec })
            .collect::<Vec<_>>();
        for spec in specs {
            match HarnessId::user_defined(&spec.id) {
                Ok(harness) if !entries.iter().any(|entry| entry.harness == harness) => {
                    entries.push(Entry { harness, spec });
                }
                Ok(_) => rejected.push(SpecError::DuplicateId(spec.id)),
                Err(error) => rejected.push(SpecError::Invalid {
                    id: spec.id,
                    message: error.message,
                }),
            }
        }
        Self { entries, rejected }
    }

    /// Makes this the process-wide registry and returns it.
    ///
    /// Only the first install takes effect; a later call returns the registry already in use so
    /// every component keeps seeing one consistent set of Harnesses.
    #[must_use]
    pub fn install(self) -> &'static Self {
        INSTALLED.get_or_init(|| Box::leak(Box::new(self)))
    }

    /// The installed registry, or the built-ins when none was installed.
    #[must_use]
    pub fn current() -> &'static Self {
        INSTALLED.get().copied().unwrap_or_else(Self::built_in)
    }

    /// Every known Harness: built-ins first, then user specs in load order.
    pub fn harnesses(&self) -> impl Iterator<Item = HarnessId> + '_ {
        self.entries.iter().map(|entry| entry.harness)
    }

    /// Every known spec, in [`Self::harnesses`] order.
    pub fn specs(&self) -> impl Iterator<Item = &HarnessSpec> + '_ {
        self.entries.iter().map(|entry| &entry.spec)
    }

    /// The spec registered for a Harness, if any.
    #[must_use]
    pub fn spec(&self, harness: HarnessId) -> Option<&HarnessSpec> {
        self.entry(harness).map(|entry| &entry.spec)
    }

    /// User spec files that were skipped, with the reason for each.
    #[must_use]
    pub fn rejected(&self) -> &[SpecError] {
        &self.rejected
    }

    fn entry(&self, harness: HarnessId) -> Option<&Entry> {
        self.entries.iter().find(|entry| entry.harness == harness)
    }
}

impl HarnessRegistry {
    /// The spec owning a Harness's policy, or the inert spec for an unknown Harness.
    pub(crate) fn policy(&'static self, harness: HarnessId) -> &'static HarnessSpec {
        self.spec(harness).unwrap_or(&UNKNOWN)
    }

    /// The display name a Harness's spec declares; an unknown Harness shows its id.
    pub(crate) fn display_name(&'static self, harness: HarnessId) -> &'static str {
        self.spec(harness)
            .map_or_else(|| harness.wire_value(), |spec| spec.name.as_str())
    }
}
