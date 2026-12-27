//! Setup's optional sources step: what a row is, what it says, and which sources it suggests.
//!
//! A row is a repository or marketplace the person typed or accepted from a suggestion. Add
//! fetches and previews it through the same pipeline as Add from Git: a plain repository then
//! installs in one click, and a marketplace lists its plugins to choose from. Nothing here
//! grants trust: a plugin asking for permissions asks once, in the dialog any install opens.
//! How an install ended shows on its row, never in a notification that leads out of Setup.

use crate::routes::discover::install::one_click_install::{
    InstallEnd, Replaced, UNDO_REPLACE, UndoReplace, replaced_words, undo_words,
};
use crate::routes::setup::setup_presenters::library_size_label;
use desktop_ui::primitives::status::Tone;
use domain::upstream::{ProposedSource, UpstreamName};
use runtime::sources::{GitPreview, Marketplace};
use std::sync::Arc;

/// The repositories Setup suggests, chosen by hand: broad skill collections a new person can
/// start from, never one that serves a single company's product.
const SUGGESTED_SOURCES: [&str; 3] = [
    "https://github.com/mattpocock/skills",
    "https://github.com/obra/superpowers",
    "https://github.com/anthropics/skills",
];

pub(crate) const FIELD_LABEL: &str = "Repository or marketplace address";
pub(crate) const FIELD_PLACEHOLDER: &str = "github.com/owner/repository";
pub(crate) const FIELD_ERROR: &str =
    "Paste a repository address, like github.com/owner/repository.";
pub(crate) const PRIVATE_NOTE: &str = "Private repositories use your Git sign-in.";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SourceOrigin {
    Typed,
    Suggested,
    Organization,
}

pub(crate) const ORGANIZATION_ROWS: usize = 5;

/// A marketplace can hold a thousand plugins, and every row shown is drawn on each frame.
pub(crate) const PLUGIN_ROWS: usize = 50;

#[derive(Clone, Debug)]
pub(crate) enum SourceState {
    Suggested,
    Checking {
        add: bool,
    },
    Repository(Arc<GitPreview>),
    Marketplace {
        marketplace: Arc<Marketplace>,
        chosen: Vec<UpstreamName>,
        choosing: bool,
        /// How many of its plugins the list shows; the rest wait behind Show more.
        shown: usize,
    },
    Installing(Adding),
    Added {
        items: usize,
        replaced: Vec<Replaced>,
        undo: UndoReplace,
    },
    NotAdded {
        reason: NotAddedReason,
        before: Box<Self>,
    },
    Failed {
        message: String,
        retryable: bool,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Adding {
    Items(usize),
    Plugins(usize),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum NotAddedReason {
    Closed,
    KeptYours,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RowAction {
    Add,
    AddAgain,
    TryAgain,
    UndoReplace,
}

impl RowAction {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Add => "Add",
            Self::AddAgain => "Add…",
            Self::TryAgain => "Try again",
            Self::UndoReplace => UNDO_REPLACE,
        }
    }
}

pub(crate) const fn row_action(state: &SourceState) -> Option<RowAction> {
    match state {
        SourceState::Repository(_) => Some(RowAction::Add),
        SourceState::NotAdded { .. } => Some(RowAction::AddAgain),
        SourceState::Failed {
            retryable: true, ..
        } => Some(RowAction::TryAgain),
        SourceState::Added {
            replaced,
            undo: UndoReplace::Offered | UndoReplace::Failed,
            ..
        } if !replaced.is_empty() => Some(RowAction::UndoReplace),
        _ => None,
    }
}

pub(crate) const fn removable(state: &SourceState) -> bool {
    matches!(
        state,
        SourceState::Failed { .. } | SourceState::NotAdded { .. }
    )
}

pub(crate) fn remove_label(name: &str) -> String {
    format!("Remove {name}")
}

/// A row's state once its installs ended (`ends`, one per install, in order), from `before`,
/// the state they started in. Anything installed is Added, with every item and replaced skill
/// counted; otherwise a failure says why, and a closed dialog or Keep yours adds nothing.
pub(crate) fn state_after(ends: Vec<InstallEnd>, before: SourceState) -> SourceState {
    let mut items = 0;
    let mut replaced = Vec::new();
    let mut added = false;
    let mut failure = None;
    let mut reason = NotAddedReason::KeptYours;
    for end in ends {
        match end {
            InstallEnd::Installed {
                items: count,
                replaced: skills,
                ..
            } => {
                added = true;
                items += count;
                replaced.extend(skills);
            }
            InstallEnd::Failed(line) => failure = failure.or(Some(line)),
            InstallEnd::Cancelled => reason = NotAddedReason::Closed,
            InstallEnd::KeptYours => {}
        }
    }
    match (added, failure) {
        (true, _) => SourceState::Added {
            items,
            replaced,
            undo: UndoReplace::Offered,
        },
        (false, Some(line)) => SourceState::Failed {
            message: line,
            retryable: true,
        },
        (false, None) => SourceState::NotAdded {
            reason,
            before: Box::new(before),
        },
    }
}

/// The repository, and the branch and folder of a link to one: a folder is not its repository.
fn source_identity(source: &ProposedSource) -> String {
    let mut identity = source.url.identity().to_ascii_lowercase();
    if let Some(reference) = &source.reference {
        identity.push('@');
        identity.push_str(reference.as_str());
    }
    if let Some(folder) = &source.path {
        identity.push('/');
        identity.push_str(folder.as_str());
    }
    identity
}

#[derive(Clone, Debug)]
pub(crate) struct SourceRow {
    pub(crate) source: ProposedSource,
    pub(crate) origin: SourceOrigin,
    pub(crate) state: SourceState,
}

impl SourceRow {
    pub(crate) fn new(source: ProposedSource, origin: SourceOrigin) -> Self {
        Self {
            source,
            origin,
            state: if origin == SourceOrigin::Typed {
                SourceState::Checking { add: true }
            } else {
                SourceState::Suggested
            },
        }
    }

    pub(crate) fn name(&self) -> String {
        let repository = self.source.url.short_name();
        match &self.source.path {
            Some(folder) => format!("{repository}/{folder}"),
            None => repository,
        }
    }

    pub(crate) fn identity(&self) -> String {
        source_identity(&self.source)
    }

    fn is_untouched_offer(&self) -> bool {
        self.origin != SourceOrigin::Typed
            && match &self.state {
                SourceState::Suggested
                | SourceState::Checking { add: false }
                | SourceState::Repository(_) => true,
                SourceState::Marketplace {
                    chosen, choosing, ..
                } => chosen.is_empty() && !choosing,
                SourceState::Checking { add: true }
                | SourceState::Installing(_)
                | SourceState::Added { .. }
                | SourceState::NotAdded { .. }
                | SourceState::Failed { .. } => false,
            }
    }
}

pub(crate) fn bring_to_top(rows: &mut Vec<SourceRow>, source: ProposedSource) -> bool {
    let identity = source_identity(&source);
    let (row, fetch) = rows
        .iter()
        .position(|row| row.identity() == identity)
        .map_or_else(
            || (SourceRow::new(source, SourceOrigin::Typed), true),
            |index| {
                let mut row = rows.remove(index);
                // Typed, a suggestion is fetched with the person's own sign-in, and joins
                // their own sources.
                if row.origin != SourceOrigin::Typed {
                    row.origin = SourceOrigin::Typed;
                }
                match &mut row.state {
                    SourceState::Marketplace { choosing, .. } => *choosing = true,
                    // A preview still being read now adds what it finds.
                    SourceState::Checking { add } => *add = true,
                    _ => {}
                }
                let fetch = matches!(
                    row.state,
                    SourceState::Suggested | SourceState::Failed { .. }
                );
                (row, fetch)
            },
        );
    rows.insert(0, row);
    fetch
}

pub(crate) const SUGGESTED_HEADING: &str = "Suggested";
pub(crate) const SUGGESTED_REASON: &str = "Chosen by the Kitling team";

#[derive(Debug, Default, Eq, PartialEq)]
pub(crate) struct RowGroups {
    pub(crate) own: Vec<usize>,
    pub(crate) organization: Vec<usize>,
    pub(crate) suggested: Vec<usize>,
}

/// An offer of a source Kitling already has is left out (`existing` holds lowercase identities);
/// a row the person acted on stays, since adding it makes it one of them.
pub(crate) fn group_rows(rows: &[SourceRow], existing: &[String]) -> RowGroups {
    let mut groups = RowGroups::default();
    for (index, row) in rows.iter().enumerate() {
        if row.is_untouched_offer() && existing.contains(&row.identity()) {
            continue;
        }
        match row.origin {
            SourceOrigin::Typed => groups.own.push(index),
            SourceOrigin::Organization => groups.organization.push(index),
            SourceOrigin::Suggested => groups.suggested.push(index),
        }
    }
    groups
}

pub(crate) const fn suggestion_reason(origin: SourceOrigin) -> &'static str {
    match origin {
        SourceOrigin::Suggested => SUGGESTED_REASON,
        SourceOrigin::Typed | SourceOrigin::Organization => "",
    }
}

pub(crate) const fn is_busy(state: &SourceState) -> bool {
    matches!(
        state,
        SourceState::Checking { .. }
            | SourceState::Installing(_)
            | SourceState::Added {
                undo: UndoReplace::Undoing,
                ..
            }
    )
}

pub(crate) fn row_status(row: &SourceRow) -> (String, Tone) {
    match &row.state {
        SourceState::Suggested => (suggestion_reason(row.origin).to_owned(), Tone::Neutral),
        SourceState::Checking { .. } => (
            format!("Checking {}", row.source.url.identity()),
            Tone::Neutral,
        ),
        SourceState::Repository(preview) => (
            format!(
                "Repository with {}",
                library_size_label(preview_count(preview))
            ),
            Tone::Neutral,
        ),
        SourceState::Marketplace {
            marketplace,
            chosen,
            ..
        } => {
            let plugins = plugins_label(marketplace.catalog.plugins.len(), "Marketplace with ");
            let line = if chosen.is_empty() {
                plugins
            } else {
                format!("{plugins}, {} chosen", chosen.len())
            };
            (line, Tone::Neutral)
        }
        SourceState::Installing(Adding::Items(count)) => {
            (format!("Adding {}…", items_label(*count)), Tone::Neutral)
        }
        SourceState::Installing(Adding::Plugins(count)) => (
            format!("Adding {}…", plugins_label(*count, "")),
            Tone::Neutral,
        ),
        SourceState::Added {
            items,
            replaced,
            undo,
        } => added_status(*items, replaced, *undo),
        SourceState::NotAdded { reason, .. } => (
            match reason {
                NotAddedReason::Closed => "Not added: you closed the questions",
                NotAddedReason::KeptYours => "Not added: you kept your own",
            }
            .to_owned(),
            Tone::Warning,
        ),
        SourceState::Failed { message, .. } => (message.clone(), Tone::Error),
    }
}

fn added_status(items: usize, replaced: &[Replaced], undo: UndoReplace) -> (String, Tone) {
    let added = format!("Added {}", items_label(items));
    let Some(replaced_words) = replaced_words(replaced) else {
        return (added, Tone::Success);
    };
    match (undo, undo_words(replaced, undo)) {
        (UndoReplace::Undoing, Some(words)) => (words, Tone::Neutral),
        (UndoReplace::Done, Some(words)) => (format!("{added}, {words}"), Tone::Success),
        (UndoReplace::Failed, Some(words)) => (words, Tone::Warning),
        _ => (format!("{added}, {replaced_words}"), Tone::Success),
    }
}

fn items_label(count: usize) -> String {
    crate::presenters::counted(count, "item", "items")
}

fn plugins_label(count: usize, prefix: &str) -> String {
    format!(
        "{prefix}{}",
        crate::presenters::counted(count, "plugin", "plugins")
    )
}

pub(crate) fn preview_count(preview: &GitPreview) -> usize {
    preview
        .preview
        .members
        .iter()
        .filter(|member| member.preview.is_ok())
        .count()
}

pub(crate) fn add_plugins_label(count: usize) -> String {
    plugins_label(count, "Add ")
}

/// Setup's suggestions, in order.
pub(crate) fn suggested_sources() -> Vec<ProposedSource> {
    SUGGESTED_SOURCES
        .iter()
        .filter_map(|address| ProposedSource::parse(address, None, None).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routes::discover::install::one_click_install::{InstallEnd, Replaced};

    #[test]
    fn every_suggestion_parses_in_order() {
        let names = suggested_sources()
            .iter()
            .map(|source| source.url.short_name())
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            ["mattpocock/skills", "obra/superpowers", "anthropics/skills"]
        );
    }

    #[test]
    fn an_offer_of_a_source_kitling_has_is_left_out_until_it_is_acted_on() {
        let existing = ["github.com/acme/one".to_owned()];
        for (origin, state, shown) in [
            (SourceOrigin::Suggested, SourceState::Suggested, false),
            (
                SourceOrigin::Suggested,
                SourceState::Checking { add: false },
                false,
            ),
            (SourceOrigin::Organization, SourceState::Suggested, false),
            (
                SourceOrigin::Suggested,
                SourceState::Checking { add: true },
                true,
            ),
            (SourceOrigin::Suggested, added(1, Vec::new()), true),
            (SourceOrigin::Typed, SourceState::Suggested, true),
        ] {
            let mut row = SourceRow::new(source("https://github.com/acme/One"), origin);
            row.state = state.clone();
            let groups = group_rows(&[row], &existing);
            assert_eq!(
                groups != RowGroups::default(),
                shown,
                "{origin:?}, {state:?}"
            );
        }
    }

    fn added(items: usize, replaced: Vec<Replaced>) -> SourceState {
        SourceState::Added {
            items,
            replaced,
            undo: UndoReplace::Offered,
        }
    }

    fn replaced(name: &str) -> Replaced {
        Replaced {
            resource_id: desktop_app::test_id::<domain::identifiers::ResourceId>(name),
            name: name.to_owned(),
            before: None,
            installed: None,
        }
    }

    fn row(state: SourceState) -> SourceRow {
        let mut row = SourceRow::new(
            source("https://github.com/acme/grepika"),
            SourceOrigin::Typed,
        );
        row.state = state;
        row
    }

    #[test]
    fn an_install_shows_its_result_on_the_row() {
        let adding = row(SourceState::Installing(Adding::Plugins(1)));
        assert_eq!(row_status(&adding).0, "Adding 1 plugin…");
        assert_eq!(
            row_status(&row(SourceState::Installing(Adding::Items(14)))).0,
            "Adding 14 items…"
        );
        let state = state_after(
            vec![InstallEnd::Installed {
                whole: true,
                items: 14,
                replaced: vec![replaced("study")],
            }],
            SourceState::Suggested,
        );
        let done = row(state);
        assert_eq!(
            row_status(&done),
            ("Added 14 items, study replaced".to_owned(), Tone::Success)
        );
        assert_eq!(row_action(&done.state), Some(RowAction::UndoReplace));
        assert_eq!(RowAction::UndoReplace.label(), "Undo replace");
        let plain = row(state_after(
            vec![InstallEnd::Installed {
                whole: true,
                items: 1,
                replaced: Vec::new(),
            }],
            SourceState::Suggested,
        ));
        assert_eq!(row_status(&plain).0, "Added 1 item");
        assert_eq!(row_action(&plain.state), None, "nothing to undo");
    }

    #[test]
    fn undo_replace_runs_in_place() {
        let undo = |undo| {
            row(SourceState::Added {
                items: 14,
                replaced: vec![replaced("study")],
                undo,
            })
        };
        let running = undo(UndoReplace::Undoing);
        assert!(is_busy(&running.state));
        assert_eq!(row_status(&running).0, "Putting your study back…");
        assert_eq!(row_action(&running.state), None);
        let back = undo(UndoReplace::Done);
        assert_eq!(
            row_status(&back),
            (
                "Added 14 items, your study is back".to_owned(),
                Tone::Success
            )
        );
        assert_eq!(row_action(&back.state), None);
        let failed = undo(UndoReplace::Failed);
        assert_eq!(
            row_status(&failed),
            ("Couldn't undo the replace.".to_owned(), Tone::Warning)
        );
        assert_eq!(row_action(&failed.state), Some(RowAction::UndoReplace));
    }

    #[test]
    fn a_closed_dialog_or_a_failure_is_said_on_the_row() {
        let before = SourceState::Suggested;
        let closed = row(state_after(vec![InstallEnd::Cancelled], before.clone()));
        assert_eq!(
            row_status(&closed),
            (
                "Not added: you closed the questions".to_owned(),
                Tone::Warning
            )
        );
        assert_eq!(row_action(&closed.state), Some(RowAction::AddAgain));
        assert!(removable(&closed.state));
        assert_eq!(RowAction::AddAgain.label(), "Add…");
        let kept = row(state_after(vec![InstallEnd::KeptYours], before.clone()));
        assert_eq!(row_status(&kept).0, "Not added: you kept your own");
        let failed = row(state_after(
            vec![InstallEnd::Failed("Couldn't reach github.com".to_owned())],
            before.clone(),
        ));
        assert_eq!(
            row_status(&failed),
            ("Couldn't reach github.com".to_owned(), Tone::Error)
        );
        assert_eq!(row_action(&failed.state), Some(RowAction::TryAgain));
        assert!(removable(&failed.state));
        assert_eq!(remove_label("acme/skills"), "Remove acme/skills");
        let some = row(state_after(
            vec![
                InstallEnd::Cancelled,
                InstallEnd::Installed {
                    whole: true,
                    items: 3,
                    replaced: Vec::new(),
                },
            ],
            before,
        ));
        assert_eq!(
            row_status(&some).0,
            "Added 3 items",
            "one plugin added is added"
        );
        assert!(!removable(&some.state), "what was added stays listed");
        assert!(!removable(&SourceState::Checking { add: true }));
    }

    fn source(address: &str) -> ProposedSource {
        ProposedSource::parse(address, None, None).unwrap_or_else(|error| panic!("{error}"))
    }

    #[test]
    fn a_typed_address_always_lands_at_the_top() {
        let mut rows = vec![
            SourceRow::new(
                source("https://github.com/acme/one"),
                SourceOrigin::Suggested,
            ),
            SourceRow::new(
                source("https://github.com/acme/two"),
                SourceOrigin::Suggested,
            ),
        ];
        assert!(bring_to_top(
            &mut rows,
            source("https://github.com/Acme/Two")
        ));
        assert_eq!(rows[0].name(), "acme/two", "an existing row moves up");
        assert_eq!(rows.len(), 2);

        assert!(bring_to_top(
            &mut rows,
            source("https://github.com/acme/three")
        ));
        assert_eq!(
            rows[0].name(),
            "acme/three",
            "a new address is added at the top"
        );

        assert!(bring_to_top(
            &mut rows,
            source("https://github.com/acme/one")
        ));
        assert_eq!(
            rows[0].name(),
            "acme/one",
            "a suggestion further down comes up too"
        );
        rows[0].state = added(2, Vec::new());
        assert!(
            !bring_to_top(&mut rows, source("https://github.com/acme/one")),
            "a row already added moves up but is not fetched again"
        );
        assert_eq!(rows[0].name(), "acme/one");
        assert_eq!(rows.len(), 3, "nothing is listed twice");
    }

    #[test]
    fn a_link_to_a_folder_is_not_its_repository() {
        let mut rows = vec![SourceRow::new(
            source("https://github.com/acme/one"),
            SourceOrigin::Suggested,
        )];
        let folder = ProposedSource::parse(
            "https://github.com/acme/one",
            Some("main"),
            Some("skills/a"),
        )
        .unwrap_or_else(|error| panic!("{error}"));
        assert!(bring_to_top(&mut rows, folder.clone()));
        assert!(!bring_to_top(&mut rows, folder), "once each");
        let names: Vec<_> = rows.iter().map(SourceRow::name).collect();
        assert_eq!(names, ["acme/one/skills/a", "acme/one"]);
    }

    #[test]
    fn suggestions_are_grouped_apart_from_typed_sources() {
        let mut rows = vec![
            SourceRow::new(
                source("https://github.com/acme/one"),
                SourceOrigin::Suggested,
            ),
            SourceRow::new(
                source("https://github.com/acme/two"),
                SourceOrigin::Suggested,
            ),
            SourceRow::new(
                source("https://github.com/team/plugins"),
                SourceOrigin::Organization,
            ),
        ];
        assert_eq!(
            group_rows(&rows, &[]),
            RowGroups {
                own: vec![],
                organization: vec![2],
                suggested: vec![0, 1],
            }
        );
        bring_to_top(&mut rows, source("https://github.com/acme/mine"));
        bring_to_top(&mut rows, source("https://github.com/acme/two"));
        bring_to_top(&mut rows, source("https://github.com/team/plugins"));
        let groups = group_rows(&rows, &[]);
        let names = |indices: &[usize]| -> Vec<String> {
            indices.iter().map(|&index| rows[index].name()).collect()
        };
        assert_eq!(
            names(&groups.own),
            ["team/plugins", "acme/two", "acme/mine"]
        );
        assert!(groups.organization.is_empty());
        assert_eq!(names(&groups.suggested), ["acme/one"]);
    }

    #[test]
    fn suggestions_say_why_they_are_offered() {
        let source = ProposedSource::parse("https://github.com/acme/tools", None, None)
            .unwrap_or_else(|error| panic!("{error}"));
        let row = SourceRow::new(source.clone(), SourceOrigin::Suggested);
        assert_eq!(row_status(&row).0, "Chosen by the Kitling team");
        assert_eq!(row.name(), "acme/tools");
        let typed = SourceRow::new(source, SourceOrigin::Typed);
        assert_eq!(row_status(&typed).0, "Checking github.com/acme/tools");
        assert_eq!(add_plugins_label(1), "Add 1 plugin");
        assert_eq!(add_plugins_label(4), "Add 4 plugins");
    }

    #[test]
    fn only_checking_and_installing_rows_are_busy() {
        assert!(is_busy(&SourceState::Checking { add: false }));
        assert!(is_busy(&SourceState::Installing(Adding::Plugins(1))));
        assert!(!is_busy(&SourceState::Suggested));
        assert!(!is_busy(&added(1, Vec::new())));
        assert!(!is_busy(&SourceState::Failed {
            message: "offline".to_owned(),
            retryable: true,
        }));
    }
}
