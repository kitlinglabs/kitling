//! What the app shows about Harnesses.
//!
//! Which ones exist and what each is called and supports ([`HarnessCatalog`], filled by
//! `runtime` from the live Harness registry, custom specs included), which are detected,
//! enabled, and active on this device ([`HarnessConfigurationReadModel`]), and the stored
//! encoding of the enabled set.

use domain::harness::HarnessId;
use domain::resource::ResourceKind;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HarnessConfigurationSnapshot {
    pub confirmed: bool,
    pub enabled_harnesses: Vec<HarnessId>,
}

impl HarnessConfigurationSnapshot {
    #[must_use]
    pub fn is_enabled_for_detection(&self, harness: HarnessId, detected: bool) -> bool {
        enabled_for_detection(
            harness,
            detected,
            self.confirmed,
            self.enabled_harnesses.contains(&harness),
        )
    }
}

/// Whether `harness` is enabled, given whether it was detected.
///
/// Built-in Harnesses follow the confirmed enable selection (every detected one before
/// confirmation); a skills-only built-in is on only once turned on, confirmed or not, so one
/// detected later never starts getting Skills by itself; a custom Harness is enabled by its spec
/// file, so whenever it is detected.
#[must_use]
pub const fn enabled_for_detection(
    harness: HarnessId,
    detected: bool,
    confirmed: bool,
    explicitly_enabled: bool,
) -> bool {
    if harness.is_skills_only() || (harness.is_built_in() && confirmed) {
        explicitly_enabled
    } else {
        detected
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HarnessCatalog {
    pub harnesses: Vec<HarnessCatalogEntry>,
    pub rejected: Vec<RejectedHarnessSpec>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HarnessCatalogEntry {
    pub harness: HarnessId,
    pub display_name: &'static str,
    pub install_url: Option<&'static str>,
    pub kinds: Vec<ResourceKind>,
    pub shared_skill_folder: Option<SharedSkillFolder>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SharedSkillFolder {
    pub folder: String,
    pub readers: Vec<HarnessId>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RejectedHarnessSpec {
    Unreadable { path: std::path::PathBuf },
    Parse { origin: String, message: String },
    Invalid { id: String, message: String },
    DuplicateId(String),
}

impl HarnessCatalog {
    pub fn ids(&self) -> impl Iterator<Item = HarnessId> + '_ {
        self.harnesses.iter().map(|entry| entry.harness)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeviceHarnessState {
    pub harness: HarnessId,
    pub detected: bool,
    pub enabled: bool,
    pub active: bool,
    pub folder: Option<String>,
    pub folder_from_env: Option<String>,
}

/// A harness folder that differs from the one Kitling delivered into at the last launch.
///
/// An environment variable (`CODEX_HOME`) is set now and was not then, or the other way round.
/// Kitling holds delivery to that harness until the person chooses which folder to use.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TargetRootChange {
    pub harness: HarnessId,
    pub previous: String,
    pub current: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HarnessConfigurationReadModel {
    pub confirmed: bool,
    pub harnesses: Vec<DeviceHarnessState>,
}

/// Stable bit for a built-in harness in persisted `enabled_harnesses_mask` values.
///
/// Each new built-in takes the next unused bit even when it sorts ahead of skills-only harnesses
/// in [`HarnessId::BUILT_IN`], so existing preferences never shift.
#[must_use]
pub const fn harness_bit(harness: HarnessId) -> Option<u16> {
    match harness {
        HarnessId::ClaudeCode => Some(1 << 0),
        HarnessId::Codex => Some(1 << 1),
        HarnessId::Cursor => Some(1 << 2),
        HarnessId::OpenCode => Some(1 << 3),
        HarnessId::DeepSeek => Some(1 << 4),
        HarnessId::Pi => Some(1 << 5),
        HarnessId::Gemini => Some(1 << 6),
        HarnessId::Copilot => Some(1 << 7),
        HarnessId::Cline => Some(1 << 8),
        HarnessId::Kiro => Some(1 << 9),
        HarnessId::Amp => Some(1 << 10),
        HarnessId::Antigravity => Some(1 << 11),
        HarnessId::Omp => Some(1 << 12),
        HarnessId::Custom(_) => None,
    }
}

#[must_use]
pub fn harnesses_to_mask(harnesses: impl IntoIterator<Item = HarnessId>) -> u16 {
    harnesses.into_iter().fold(0, |mask, harness| {
        harness_bit(harness).map_or(mask, |bit| mask | bit)
    })
}

#[must_use]
pub fn harnesses_from_mask(mask: u16) -> Vec<HarnessId> {
    HarnessId::BUILT_IN
        .into_iter()
        .filter(|&harness| harness_bit(harness).is_some_and(|bit| mask & bit != 0))
        .collect()
}
