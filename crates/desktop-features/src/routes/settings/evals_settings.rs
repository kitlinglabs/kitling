//! Settings › Evals (E13; docs/evals-plan.md, "What the person chooses"): the Runs group's
//! words and how its values read and write. The harness and drafting groups are Set up evals'
//! own form ([`crate::routes::evals::eval_setup`]); this module adds what only Settings shows,
//! and the setup a change saves. A change here applies to new evals and runs: an existing eval
//! keeps the models in its own `evals/config.toml`.

use std::num::NonZeroU64;

use domain::harness::HarnessId;
use runtime::preferences::eval_setup::{EvalSetup, MAX_TRIALS_AT_ONCE, TrialsAtOnce};

pub(crate) const RUNS: &str = "Runs";
pub(crate) const TRIALS_AT_ONCE: &str = "Trials at once, per harness";
pub(crate) const TRIALS_AT_ONCE_DETAIL: &str = "More is faster and reaches usage limits sooner.";
pub(crate) const TOKEN_BUDGET: &str = "Token budget per run";
pub(crate) const TOKEN_BUDGET_DETAIL: &str =
    "A run pauses before its next trial once it reaches it.";
/// The budget field's placeholder: empty is no budget.
pub(crate) const NO_BUDGET: &str = "None";
/// Why a typed budget isn't saved.
pub(crate) const BUDGET_PROBLEM: &str =
    "Type a number of tokens, like 500k or 2M, or leave it empty for no budget.";

/// The most a budget can be: 10 billion tokens.
const MAX_RUN_TOKENS: u64 = 10_000_000_000;

/// Each choice Trials at once offers, 1 to 4.
#[must_use]
pub(crate) fn trials_at_once_choices() -> Vec<TrialsAtOnce> {
    (1..=MAX_TRIALS_AT_ONCE)
        .filter_map(TrialsAtOnce::new)
        .collect()
}

/// A typed budget: empty is none; else tokens as digits (with `,`, `_` or spaces between
/// groups), optionally scaled by `k` (thousand) or `M` (million), as in "500k" or "1.5M".
///
/// # Errors
///
/// Returns [`BUDGET_PROBLEM`] for anything else, zero, or more than 10 billion tokens.
pub(crate) fn parse_run_tokens(typed: &str) -> Result<Option<NonZeroU64>, &'static str> {
    let compact: String = typed
        .trim()
        .chars()
        .filter(|character| !matches!(character, ',' | '_' | ' '))
        .collect();
    if compact.is_empty() {
        return Ok(None);
    }
    let (number, scale) = match compact.char_indices().last() {
        Some((at, 'k' | 'K')) => (&compact[..at], 1_000_u64),
        Some((at, 'm' | 'M')) => (&compact[..at], 1_000_000),
        _ => (compact.as_str(), 1),
    };
    let (whole, fraction) = number.split_once('.').unwrap_or((number, ""));
    let digits = |text: &str| text.bytes().all(|byte| byte.is_ascii_digit());
    if whole.is_empty() || !digits(whole) || !digits(fraction) {
        return Err(BUDGET_PROBLEM);
    }
    // A fraction must come out whole: "1.5M" is 1,500,000 tokens; "1.5" isn't a count.
    let places = u32::try_from(fraction.len()).map_err(|_| BUDGET_PROBLEM)?;
    let divisor = 10_u64.checked_pow(places).ok_or(BUDGET_PROBLEM)?;
    if scale % divisor != 0 {
        return Err(BUDGET_PROBLEM);
    }
    let whole: u64 = whole.parse().map_err(|_| BUDGET_PROBLEM)?;
    let fraction: u64 = if fraction.is_empty() {
        0
    } else {
        fraction.parse().map_err(|_| BUDGET_PROBLEM)?
    };
    whole
        .checked_mul(scale)
        .and_then(|tokens| tokens.checked_add(fraction * (scale / divisor)))
        .filter(|tokens| *tokens <= MAX_RUN_TOKENS)
        .and_then(NonZeroU64::new)
        .map(Some)
        .ok_or(BUDGET_PROBLEM)
}

/// A budget as the field shows it: empty for none, else the shortest of "2M", "500k" or the
/// digits.
#[must_use]
pub(crate) fn format_run_tokens(budget: Option<NonZeroU64>) -> String {
    budget.map_or_else(String::new, |tokens| {
        let tokens = tokens.get();
        if tokens.is_multiple_of(1_000_000) {
            format!("{}M", tokens / 1_000_000)
        } else if tokens.is_multiple_of(1_000) {
            format!("{}k", tokens / 1_000)
        } else {
            tokens.to_string()
        }
    })
}

/// The setup a Settings change saves: the form's `chosen` harnesses, models and efforts, plus
/// any `previous` harness the form doesn't list (not installed now, so not shown or dropped)
/// with its model and effort, with the Runs group's `trials_at_once` and `budget`.
#[must_use]
pub(crate) fn settings_setup(
    chosen: &EvalSetup,
    listed: &[HarnessId],
    previous: Option<&EvalSetup>,
    trials_at_once: TrialsAtOnce,
    budget: Option<NonZeroU64>,
) -> EvalSetup {
    let mut models = chosen.models().clone();
    let mut efforts = chosen.efforts().clone();
    if let Some(previous) = previous {
        for (harness, model) in previous.models() {
            if !listed.contains(harness) {
                models.entry(*harness).or_insert_with(|| model.clone());
                if let Some(effort) = previous.effort_for(*harness) {
                    efforts.entry(*harness).or_insert_with(|| effort.clone());
                }
            }
        }
    }
    EvalSetup::new(models, chosen.drafting_model().clone())
        .map_or_else(|_| chosen.clone(), |setup| setup.with_efforts(efforts))
        .with_trials_at_once(trials_at_once)
        .with_run_token_budget(budget)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use runtime::preferences::eval_setup::EvalModel;

    fn tokens(count: u64) -> Option<NonZeroU64> {
        NonZeroU64::new(count)
    }

    /// The Runs group says what each control does, offers 1 to 4 trials at once, and reads a
    /// budget the way people write one.
    #[test]
    fn runs_read_budgets_as_people_write_them() {
        assert_eq!(RUNS, "Runs");
        assert_eq!(TRIALS_AT_ONCE, "Trials at once, per harness");
        assert_eq!(
            TRIALS_AT_ONCE_DETAIL,
            "More is faster and reaches usage limits sooner."
        );
        assert_eq!(TOKEN_BUDGET, "Token budget per run");
        assert_eq!(
            TOKEN_BUDGET_DETAIL,
            "A run pauses before its next trial once it reaches it."
        );
        assert_eq!(
            trials_at_once_choices()
                .iter()
                .map(|choice| choice.get())
                .collect::<Vec<_>>(),
            [1, 2, 3, 4]
        );
        for (typed, read) in [
            ("", None),
            ("  ", None),
            ("500k", tokens(500_000)),
            ("500K", tokens(500_000)),
            ("2M", tokens(2_000_000)),
            ("1.5M", tokens(1_500_000)),
            ("2.25k", tokens(2_250)),
            ("400,000", tokens(400_000)),
            ("750 000", tokens(750_000)),
            ("12345", tokens(12_345)),
            ("10000M", tokens(10_000_000_000)),
        ] {
            assert_eq!(parse_run_tokens(typed), Ok(read), "{typed:?}");
        }
        for typed in [
            "0",
            "0k",
            "1.5",
            "1.2345k",
            "k",
            "M",
            "-5k",
            "5G",
            "2 M tokens",
            "10001M",
        ] {
            assert_eq!(parse_run_tokens(typed), Err(BUDGET_PROBLEM), "{typed:?}");
        }
        assert_eq!(
            BUDGET_PROBLEM,
            "Type a number of tokens, like 500k or 2M, or leave it empty for no budget."
        );
        for (budget, shown) in [
            (None, ""),
            (tokens(500_000), "500k"),
            (tokens(2_000_000), "2M"),
            (tokens(1_500_000), "1500k"),
            (tokens(12_345), "12345"),
        ] {
            assert_eq!(format_run_tokens(budget), shown);
            assert_eq!(parse_run_tokens(shown), Ok(budget), "{shown:?} reads back");
        }
    }

    /// A change keeps a harness the form doesn't list and carries the Runs group's values.
    #[test]
    fn a_settings_change_keeps_unlisted_harnesses_and_the_runs_values() {
        let model = |name: &str| EvalModel::new(name).unwrap_or_else(|error| panic!("{error}"));
        let setup = |models: &[(HarnessId, &str)]| {
            EvalSetup::new(
                models
                    .iter()
                    .map(|(harness, name)| (*harness, model(name)))
                    .collect::<BTreeMap<_, _>>(),
                model("haiku"),
            )
            .unwrap_or_else(|error| panic!("{error}"))
        };
        let previous = setup(&[(HarnessId::ClaudeCode, "sonnet"), (HarnessId::Codex, "o3")]);
        let chosen = setup(&[(HarnessId::ClaudeCode, "opus")]);
        let four = TrialsAtOnce::new(4).unwrap_or_else(|| panic!("4 is in range"));
        let saved = settings_setup(
            &chosen,
            &[HarnessId::ClaudeCode],
            Some(&previous),
            four,
            tokens(500_000),
        );
        assert_eq!(
            saved,
            setup(&[(HarnessId::ClaudeCode, "opus"), (HarnessId::Codex, "o3")])
                .with_trials_at_once(four)
                .with_run_token_budget(tokens(500_000))
        );
        // Listed and unticked: Codex goes.
        let saved = settings_setup(
            &chosen,
            &[HarnessId::ClaudeCode, HarnessId::Codex],
            Some(&previous),
            TrialsAtOnce::ONE,
            None,
        );
        assert_eq!(saved, chosen);
    }
}
