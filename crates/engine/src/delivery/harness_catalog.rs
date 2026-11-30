//! What the app shows about Harnesses.
//!
//! Which ones exist and what each is called and supports ([`HarnessCatalog`], filled by
//! `runtime` from the live Harness registry, custom specs included), which are detected,
//! enabled, and active on this device ([`HarnessConfigurationReadModel`]), and the stored
//! encoding of the enabled set.

use domain::harness::HarnessId;
use domain::resource::ResourceKind;

/// The confirmed choice and the enabled built-in Harnesses at one moment.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HarnessConfigurationSnapshot {
    pub confirmed: bool,
    pub enabled_harnesses: Vec<HarnessId>,
}

impl HarnessConfigurationSnapshot {
    /// Whether `harness` is enabled under this configuration, given whether it was detected.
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

/// Every known Harness, built-ins first, then custom specs in load order.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HarnessCatalog {
    pub harnesses: Vec<HarnessCatalogEntry>,
    /// Custom spec files skipped at startup.
    pub rejected: Vec<RejectedHarnessSpec>,
}

/// One Harness as the app shows it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HarnessCatalogEntry {
    pub harness: HarnessId,
    pub display_name: &'static str,
    /// The page its maker says how to install it on, linked to while it is not on this device.
    pub install_url: Option<&'static str>,
    /// The Resource kinds it can receive.
    pub kinds: Vec<ResourceKind>,
    /// Its user skills folder, when other Harnesses read it too.
    pub shared_skill_folder: Option<SharedSkillFolder>,
}

/// A Harness's user skills folder that other Harnesses also read, so they get the Skills
/// Kitling writes there whether or not they are turned on.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SharedSkillFolder {
    /// The folder, spelled from the home folder (`~/.agents/skills`).
    pub folder: String,
    /// The other Harnesses that read it.
    pub readers: Vec<HarnessId>,
}

/// Why a custom Harness spec file was skipped.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RejectedHarnessSpec {
    /// The file could not be read.
    Unreadable { path: std::path::PathBuf },
    /// The file is not valid TOML.
    Parse { origin: String, message: String },
    /// The spec breaks a rule.
    Invalid { id: String, message: String },
    /// Another spec already uses this id.
    DuplicateId(String),
}

impl HarnessCatalog {
    /// Every known Harness, in catalog order.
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
    /// The folder its settings resolve to on this Mac, which Kitling delivers into, spelled
    /// from the home folder (`~/.codex`) when it is below it.
    pub folder: Option<String>,
    /// The environment variable that chose [`Self::folder`] (`CODEX_HOME`); `None` when it is
    /// the harness's default folder.
    pub folder_from_env: Option<String>,
}

/// A harness folder that differs from the one Kitling delivered into at the last launch.
///
/// An environment variable (`CODEX_HOME`) is set now and was not then, or the other way round.
/// Kitling holds delivery to that harness until the person chooses which folder to use.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TargetRootChange {
    pub harness: HarnessId,
    /// The folder Kitling delivered into before, spelled from the home folder when below it.
    pub previous: String,
    /// The folder its settings resolve to now.
    pub current: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HarnessConfigurationReadModel {
    pub confirmed: bool,
    pub harnesses: Vec<DeviceHarnessState>,
}

/// The stored encoding of the enabled built-ins: bit `i` is `HarnessId::BUILT_IN[i]`.
#[must_use]
pub fn harnesses_to_mask(harnesses: impl IntoIterator<Item = HarnessId>) -> u16 {
    harnesses.into_iter().fold(0, |mask, harness| {
        harness_index(harness).map_or(mask, |index| mask | (1 << index))
    })
}

#[must_use]
pub fn harnesses_from_mask(mask: u16) -> Vec<HarnessId> {
    HarnessId::BUILT_IN
        .into_iter()
        .enumerate()
        .filter_map(|(index, harness)| (mask & (1 << index) != 0).then_some(harness))
        .collect()
}

fn harness_index(harness: HarnessId) -> Option<usize> {
    HarnessId::BUILT_IN
        .iter()
        .position(|candidate| *candidate == harness)
}
