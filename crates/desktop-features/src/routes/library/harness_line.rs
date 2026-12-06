//! The Library's one line about AI harnesses, under its results header: that none gets the
//! Library yet, and then, when the first one arrives while Kitling runs, that it has it now.

use crate::routes::discover::discover_presenters::harness_names;
use domain::harness::HarnessId;

pub(crate) const NO_HARNESS_YET: &str = "No AI harness gets your skills yet";

pub(crate) const SET_UP_HARNESSES: &str = "Set up harnesses";

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum HarnessLine {
    #[default]
    Hidden,
    NoneActive,
    /// The first harnesses arrived while Kitling ran, after the line said none had. It stays
    /// until dismissed, never on a timer.
    Arrived(Vec<HarnessId>),
}

impl HarnessLine {
    #[must_use]
    pub(crate) fn follow(&self, active: &[HarnessId], during_setup: bool) -> Self {
        if active.is_empty() {
            return Self::NoneActive;
        }
        match self {
            Self::NoneActive if !during_setup => Self::Arrived(active.to_vec()),
            Self::Arrived(_) => Self::Arrived(active.to_vec()),
            Self::NoneActive | Self::Hidden => Self::Hidden,
        }
    }
}

#[must_use]
pub(crate) fn arrived_label(harnesses: &[HarnessId]) -> String {
    let verb = if harnesses.len() == 1 { "has" } else { "have" };
    format!("{} now {verb} your Library.", harness_names(harnesses))
}

#[cfg(test)]
mod tests {
    use super::*;
    use domain::harness::HarnessId::{ClaudeCode, Codex};

    #[test]
    fn the_line_names_the_first_harness_to_arrive() {
        let none = HarnessLine::Hidden.follow(&[], false);
        assert_eq!(none, HarnessLine::NoneActive);
        assert_eq!(
            HarnessLine::Hidden.follow(&[Codex], false),
            HarnessLine::Hidden,
            "a harness already there at the first reading is not news"
        );
        let arrived = none.follow(&[ClaudeCode], false);
        assert_eq!(arrived, HarnessLine::Arrived(vec![ClaudeCode]));
        assert_eq!(
            arrived.follow(&[ClaudeCode, Codex], false),
            HarnessLine::Arrived(vec![ClaudeCode, Codex])
        );
        assert_eq!(arrived.follow(&[], false), HarnessLine::NoneActive);
        assert_eq!(
            HarnessLine::Hidden.follow(&[ClaudeCode], false),
            HarnessLine::Hidden,
            "a dismissed line stays dismissed"
        );
    }

    #[test]
    fn a_harness_found_during_setup_is_not_announced_again() {
        assert_eq!(
            HarnessLine::NoneActive.follow(&[ClaudeCode], true),
            HarnessLine::Hidden
        );
    }

    #[test]
    fn the_arrived_line_agrees_with_how_many_arrived() {
        assert_eq!(
            arrived_label(&[ClaudeCode]),
            "Claude Code now has your Library."
        );
        assert_eq!(
            arrived_label(&[ClaudeCode, Codex]),
            "Claude Code and Codex now have your Library."
        );
    }
}
