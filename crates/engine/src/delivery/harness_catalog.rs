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
/// Until the person confirms Setup no Harness is enabled, so nothing is adopted from or
/// delivered into a Harness folder. Once confirmed, a built-in Harness (skills-only included)
/// follows the saved choice, so one detected later never starts getting Skills by itself; a
/// custom Harness is enabled by its spec file, so whenever it is detected.
#[must_use]
pub const fn enabled_for_detection(
    harness: HarnessId,
    detected: bool,
    confirmed: bool,
    explicitly_enabled: bool,
) -> bool {
    if !confirmed {
        false
    } else if harness.is_built_in() {
        explicitly_enabled
    } else {
        detected
    }
}

/// Where the person is with their AI harnesses, as the sidebar, the empty pages and the
/// notices say it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SetupStage {
    /// Setup is not confirmed yet, so nothing is delivered.
    NotSetUp,
    /// Setup is confirmed with no harness enabled: the Library stays in Kitling.
    LibraryOnly,
    /// At least one harness is enabled, whether or not it is on this Mac now.
    Delivering,
}

impl SetupStage {
    /// The stage of the `saved` harness choice, with `harnesses` (this Mac's) for the custom
    /// harnesses, which are enabled by being found.
    #[must_use]
    pub fn of(saved: &HarnessConfigurationSnapshot, harnesses: &[DeviceHarnessState]) -> Self {
        if !saved.confirmed {
            return Self::NotSetUp;
        }
        let custom_found = harnesses
            .iter()
            .any(|state| !state.harness.is_built_in() && state.detected);
        if saved.enabled_harnesses.is_empty() && !custom_found {
            Self::LibraryOnly
        } else {
            Self::Delivering
        }
    }
}

/// The built-in harnesses found on this Mac to offer the Library to: found, not on, never offered
/// before, and ones Setup would suggest (so no skills-only one), in [`HarnessId::BUILT_IN`] order.
#[must_use]
pub fn harnesses_to_offer(
    detected: &[HarnessId],
    enabled: &[HarnessId],
    offered: &[HarnessId],
) -> Vec<HarnessId> {
    HarnessId::BUILT_IN
        .into_iter()
        .filter(|harness| {
            suggested_for_setup(*harness, detected.contains(harness))
                && !enabled.contains(harness)
                && !offered.contains(harness)
        })
        .collect()
}

/// Whether Setup pre-ticks `harness` before the person has confirmed a choice.
///
/// Every detected Harness is suggested except a skills-only one, which the person turns on
/// deliberately.
#[must_use]
pub const fn suggested_for_setup(harness: HarnessId, detected: bool) -> bool {
    detected && !harness.is_skills_only()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_enabled_until_setup_is_confirmed() {
        let custom = HarnessId::parse("my-tool").unwrap_or_else(|error| panic!("{error:?}"));
        for (harness, detected, chosen) in [
            (HarnessId::ClaudeCode, true, false),
            (HarnessId::ClaudeCode, true, true),
            (HarnessId::Gemini, true, true),
            (custom, true, false),
        ] {
            assert!(
                !enabled_for_detection(harness, detected, false, chosen),
                "{harness:?}: detected {detected}, chosen {chosen}"
            );
        }
    }

    #[test]
    fn once_set_up_built_ins_follow_the_choice_and_custom_ones_detection() {
        let custom = HarnessId::parse("my-tool").unwrap_or_else(|error| panic!("{error:?}"));
        for ((harness, detected, confirmed, chosen), enabled) in [
            ((HarnessId::ClaudeCode, true, true, true), true),
            ((HarnessId::ClaudeCode, false, true, true), true),
            ((HarnessId::ClaudeCode, true, true, false), false),
            ((HarnessId::Gemini, true, true, false), false),
            ((HarnessId::Gemini, true, true, true), true),
            ((custom, true, true, false), true),
            ((custom, false, true, false), false),
        ] {
            assert_eq!(
                enabled_for_detection(harness, detected, confirmed, chosen),
                enabled,
                "{harness:?}: detected {detected}, confirmed {confirmed}, chosen {chosen}"
            );
        }
    }

    #[test]
    fn the_setup_stage_follows_the_saved_choice() {
        let custom = HarnessId::parse("my-tool").unwrap_or_else(|error| panic!("{error:?}"));
        let found = |harness: HarnessId, detected: bool| DeviceHarnessState {
            harness,
            detected,
            enabled: false,
            active: false,
            folder: None,
            folder_from_env: None,
        };
        for ((confirmed, chosen, harnesses), stage) in [
            ((false, vec![], vec![]), SetupStage::NotSetUp),
            (
                (
                    false,
                    vec![HarnessId::ClaudeCode],
                    vec![found(custom, true)],
                ),
                SetupStage::NotSetUp,
            ),
            ((true, vec![], vec![]), SetupStage::LibraryOnly),
            (
                (true, vec![], vec![found(HarnessId::ClaudeCode, true)]),
                SetupStage::LibraryOnly,
            ),
            (
                (true, vec![], vec![found(custom, false)]),
                SetupStage::LibraryOnly,
            ),
            (
                (true, vec![], vec![found(custom, true)]),
                SetupStage::Delivering,
            ),
            (
                (
                    true,
                    vec![HarnessId::ClaudeCode],
                    vec![found(HarnessId::ClaudeCode, true)],
                ),
                SetupStage::Delivering,
            ),
            (
                (
                    true,
                    vec![HarnessId::Cursor],
                    vec![found(HarnessId::Cursor, false)],
                ),
                SetupStage::Delivering,
            ),
        ] {
            let saved = HarnessConfigurationSnapshot {
                confirmed,
                enabled_harnesses: chosen.clone(),
            };
            assert_eq!(
                SetupStage::of(&saved, &harnesses),
                stage,
                "confirmed {confirmed}, chosen {chosen:?}, harnesses {harnesses:?}"
            );
        }
    }

    #[test]
    fn a_found_built_in_is_offered_once_in_catalog_order_never_skills_only() {
        use HarnessId::{ClaudeCode, Codex, Cursor, Gemini};
        let custom = HarnessId::parse("my-tool").unwrap_or_else(|error| panic!("{error:?}"));
        for ((detected, enabled, offered), expected) in [
            (
                (vec![Cursor, ClaudeCode], vec![], vec![]),
                vec![ClaudeCode, Cursor],
            ),
            (
                (vec![ClaudeCode, Cursor], vec![ClaudeCode], vec![]),
                vec![Cursor],
            ),
            (
                (vec![ClaudeCode, Cursor], vec![], vec![Cursor]),
                vec![ClaudeCode],
            ),
            ((vec![Gemini, custom], vec![], vec![]), vec![]),
            ((vec![], vec![Codex], vec![]), vec![]),
            ((vec![Codex], vec![], vec![Codex]), vec![]),
        ] {
            assert_eq!(
                harnesses_to_offer(&detected, &enabled, &offered),
                expected,
                "detected {detected:?}, enabled {enabled:?}, offered {offered:?}"
            );
        }
    }

    #[test]
    fn setup_suggests_detected_harnesses_that_are_not_skills_only() {
        let custom = HarnessId::parse("my-tool").unwrap_or_else(|error| panic!("{error:?}"));
        for ((harness, detected), suggested) in [
            ((HarnessId::ClaudeCode, true), true),
            ((HarnessId::ClaudeCode, false), false),
            ((HarnessId::Gemini, true), false),
            ((HarnessId::Gemini, false), false),
            ((custom, true), true),
            ((custom, false), false),
        ] {
            assert_eq!(
                suggested_for_setup(harness, detected),
                suggested,
                "{harness:?}: detected {detected}"
            );
        }
    }
}
