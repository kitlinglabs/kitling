use domain::eval_suite::EvalEffort;
use domain::harness::HarnessId::{ClaudeCode, Cursor};
use runtime::evals::{CatalogModel, EvalHarness};

use super::*;

fn effort(word: &str) -> EvalEffort {
    EvalEffort::new(word).unwrap_or_else(|error| panic!("{error}"))
}

fn efforts(words: &[&str]) -> Vec<EvalEffort> {
    words.iter().map(|word| effort(word)).collect()
}

fn model(id: &str, name: &str, levels: Option<&[&str]>) -> CatalogModel {
    CatalogModel {
        id: id.to_owned(),
        name: name.to_owned(),
        description: String::new(),
        efforts: levels.map(efforts),
        default_effort: None,
    }
}

/// Claude Code listing Opus 5.5 (low to max), Opus 4.6 (no xhigh), and Haiku 4.5 (no effort).
fn claude_code() -> ModelCatalog {
    ModelCatalog::of(
        &EvalHarness::of(ClaudeCode, Some("2.1.332".to_owned())).with_models(vec![
            model(
                "opus",
                "Opus 5.5",
                Some(&["low", "medium", "high", "xhigh", "max"]),
            ),
            model(
                "claude-opus-4-6",
                "Opus 4.6",
                Some(&["low", "medium", "high", "max"]),
            ),
            model("claude-haiku-4-5", "Haiku 4.5", Some(&[])),
        ]),
    )
}

fn chosen(model: &str, level: Option<&str>) -> ModelValue {
    ModelValue {
        pick: ModelPick::Chosen(model.to_owned()),
        effort: level.map(effort),
    }
}

/// A new model keeps the effort when it takes it; one that doesn't (Opus 4.6 has no Extra high,
/// Haiku takes none) goes back to Default, and its effort row has nothing to offer.
#[test]
fn a_model_without_the_chosen_effort_resets_it_to_default() {
    let catalog = claude_code();
    let high = chosen("opus", Some("high"));
    assert_eq!(
        catalog.with_model(&high, ModelPick::Chosen("claude-opus-4-6".to_owned())),
        chosen("claude-opus-4-6", Some("high"))
    );
    let extra_high = chosen("opus", Some("xhigh"));
    assert_eq!(
        catalog.with_model(&extra_high, ModelPick::Chosen("claude-opus-4-6".to_owned())),
        chosen("claude-opus-4-6", None)
    );
    assert_eq!(
        catalog.with_model(&high, ModelPick::Chosen("claude-haiku-4-5".to_owned())),
        chosen("claude-haiku-4-5", None)
    );
    assert!(
        catalog
            .efforts(&ModelPick::Chosen("claude-haiku-4-5".to_owned()))
            .is_empty(),
        "Haiku takes no effort: no effort row"
    );
    // A typed model ID takes the harness's own levels.
    assert_eq!(
        catalog.with_model(&extra_high, ModelPick::Other).effort,
        Some(effort("xhigh"))
    );
}

/// A harness that takes no effort offers none, whatever its models.
#[test]
fn a_harness_without_effort_offers_none() {
    let catalog = ModelCatalog::of(&EvalHarness::of(Cursor, Some("1.0".to_owned())));
    assert!(catalog.efforts(&ModelPick::Other).is_empty());
    assert!(catalog.efforts(&ModelPick::Unchosen).is_empty());
}

/// The button names the catalog's model and the effort ("Opus 5.5 · High"), only the model at
/// Default, and the raw id of a model the catalog doesn't list.
#[test]
fn labels_name_the_catalog_model_and_its_effort() {
    let mut catalog = claude_code();
    assert_eq!(
        catalog.label(&chosen("opus", Some("high"))),
        "Opus 5.5 · High"
    );
    assert_eq!(
        catalog.label(&chosen("opus", Some("xhigh"))),
        "Opus 5.5 · Extra high"
    );
    assert_eq!(catalog.label(&chosen("opus", None)), "Opus 5.5");
    assert_eq!(
        catalog.label(&chosen("claude-sonnet-9", Some("low"))),
        "claude-sonnet-9 · Low"
    );
    assert_eq!(catalog.label(&ModelValue::default()), CHOOSE_MODEL);
    catalog.offer("claude-sonnet-9");
    assert_eq!(
        catalog
            .models
            .last()
            .map(|model| (model.name.as_str(), model.efforts.len())),
        Some(("claude-sonnet-9", 5)),
        "an offered model is named by its id and takes the harness's levels"
    );

    let catalogs = ModelCatalogs::of(&[EvalHarness::of(ClaudeCode, Some("2.1.332".to_owned()))
        .with_models(vec![model("opus", "Opus 5.5", None)])]);
    let high = effort("high");
    assert_eq!(
        catalogs
            .choice(ClaudeCode, Some("opus"), Some(&high))
            .as_deref(),
        Some("Opus 5.5 · High")
    );
    assert_eq!(
        catalogs.choice(ClaudeCode, Some("haiku"), None).as_deref(),
        Some("haiku")
    );
    assert_eq!(
        catalogs.choice(ClaudeCode, None, Some(&high)).as_deref(),
        Some("High effort")
    );
    assert_eq!(catalogs.choice(ClaudeCode, None, None), None);
}
