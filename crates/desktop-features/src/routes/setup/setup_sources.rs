//! Setup's optional sources step: what a row is, what it says, and which sources it suggests.
//!
//! A row is a repository or marketplace the person typed or accepted from a suggestion. Add
//! fetches and previews it through the same pipeline as Add from Git: a plain repository then
//! installs in one click, and a marketplace lists its plugins to choose from. Nothing here
//! grants trust: a plugin asking for permissions asks once, in the dialog any install opens.
//! How an install ended shows on its row, never in a notification that leads out of Setup.

use crate::routes::library::library_session_controller::one_click::{
    InstallEnd, Replaced, UNDO_REPLACE, UndoReplace, replaced_words, undo_words,
};
use crate::routes::setup::setup_presenters::library_size_label;
use desktop_ui::primitives::status::Tone;
use domain::upstream::{ProposedSource, UpstreamName};
use runtime::discovery::DirectoryEntry;
use runtime::sources::{GitPreview, Marketplace};
use std::collections::BTreeMap;
use std::sync::Arc;

/// How many popular repositories the step suggests.
pub(crate) const POPULAR_SUGGESTIONS: usize = 2;

pub(crate) const FIELD_LABEL: &str = "Repository or marketplace address";
pub(crate) const FIELD_PLACEHOLDER: &str = "github.com/owner/repository";
pub(crate) const FIELD_ERROR: &str =
    "Paste a repository address, like github.com/owner/repository.";
pub(crate) const PRIVATE_NOTE: &str = "Private repositories use your Git sign-in.";

/// The address to fetch for what the person typed: `github.com/owner/repo` gains `https://`,
/// and a trailing slash goes. A scheme they typed is kept.
pub(crate) fn source_address(typed: &str) -> String {
    let typed = typed.trim().trim_end_matches('/');
    if typed.contains("://") || typed.starts_with("git@") {
        typed.to_owned()
    } else {
        format!("https://{typed}")
    }
}

/// Why a row is in the list.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SourceOrigin {
    /// The person typed it.
    Typed,
    /// One of the most-installed repositories in the Kitling directory.
    Popular,
    /// A repository with plugins in one of the person's GitHub organizations.
    Organization,
}

/// How many organization repositories show before "Show N more".
pub(crate) const ORGANIZATION_ROWS: usize = 5;

/// Where a row stands.
#[derive(Clone, Debug)]
pub(crate) enum SourceState {
    /// A suggestion not added yet.
    Suggested,
    /// Being read; `add` when someone asked to add it, not only to see what it is.
    Checking {
        add: bool,
    },
    /// A repository read and ready to install, waiting for Add.
    Repository(Arc<GitPreview>),
    /// A marketplace read and its plugins listed; `choosing` while the list is open.
    Marketplace {
        marketplace: Arc<Marketplace>,
        chosen: Vec<UpstreamName>,
        choosing: bool,
    },
    /// Installing what [`Adding`] says.
    Installing(Adding),
    /// Installed: how many skills, agents and commands, the person's own that Replace replaced,
    /// and where Undo replace stands.
    Added {
        items: usize,
        replaced: Vec<Replaced>,
        undo: UndoReplace,
    },
    /// Nothing was added, for `reason`; Add… goes back to `before` and adds it again.
    NotAdded {
        reason: NotAddedReason,
        before: Box<Self>,
    },
    Failed(String),
}

/// What a row is installing: a repository's items, or a marketplace's chosen plugins.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Adding {
    Items(usize),
    Plugins(usize),
}

/// Why nothing was added.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum NotAddedReason {
    /// The person closed the questions.
    Closed,
    /// The person kept their own of every name.
    KeptYours,
}

/// A row's one action besides opening a marketplace's plugins.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RowAction {
    /// Add a repository read and ready.
    Add,
    /// Add again what was not added, asking the questions again.
    AddAgain,
    /// Read it again after a failure.
    TryAgain,
    /// Put back the person's own that Replace replaced.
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

/// The row's action in `state`, if any.
pub(crate) const fn row_action(state: &SourceState) -> Option<RowAction> {
    match state {
        SourceState::Repository(_) => Some(RowAction::Add),
        SourceState::NotAdded { .. } => Some(RowAction::AddAgain),
        SourceState::Failed(_) => Some(RowAction::TryAgain),
        SourceState::Added {
            replaced,
            undo: UndoReplace::Offered | UndoReplace::Failed,
            ..
        } if !replaced.is_empty() => Some(RowAction::UndoReplace),
        _ => None,
    }
}

/// Whether a row can be taken off the list: one that failed or added nothing. A row that added
/// something stays, to say so, and a busy row finishes first.
pub(crate) const fn removable(state: &SourceState) -> bool {
    matches!(state, SourceState::Failed(_) | SourceState::NotAdded { .. })
}

/// The accessible name and tooltip of a row's Remove: "Remove acme/skills".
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
        (false, Some(line)) => SourceState::Failed(line),
        (false, None) => SourceState::NotAdded {
            reason,
            before: Box::new(before),
        },
    }
}

/// One source in the step.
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

    /// The row's name: the repository as `owner/repository`.
    pub(crate) fn name(&self) -> String {
        self.source.url.short_name()
    }

    /// The repository's identity, which tells two rows (or a row and a source) apart. GitHub
    /// names ignore case, so neither does this.
    pub(crate) fn identity(&self) -> String {
        self.source.url.identity().to_ascii_lowercase()
    }
}

/// Puts a typed `source` first, right under the field where the person is looking: a row
/// already listed moves up (a marketplace's plugin list opens again), else a new row is added.
/// Returns whether to fetch it: a new row, a suggestion, or one that failed.
pub(crate) fn bring_to_top(rows: &mut Vec<SourceRow>, source: ProposedSource) -> bool {
    let identity = source.url.identity().to_ascii_lowercase();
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
                let fetch = matches!(row.state, SourceState::Suggested | SourceState::Failed(_));
                (row, fetch)
            },
        );
    rows.insert(0, row);
    fetch
}

/// The heading over the directory suggestions, and the line that says where they come from.
pub(crate) const SUGGESTED_HEADING: &str = "Suggested";
pub(crate) const SUGGESTED_REASON: &str = "Popular in the Kitling directory";

/// The rows' indices by group, each in list order.
#[derive(Debug, Default, Eq, PartialEq)]
pub(crate) struct RowGroups {
    /// What the person typed.
    pub(crate) own: Vec<usize>,
    /// Found in their GitHub organizations.
    pub(crate) organization: Vec<usize>,
    /// Popular in the Kitling directory.
    pub(crate) suggested: Vec<usize>,
}

/// Groups the rows. A suggestion the person types moves to their own, since `bring_to_top`
/// makes it typed.
pub(crate) fn group_rows(rows: &[SourceRow]) -> RowGroups {
    let mut groups = RowGroups::default();
    for (index, row) in rows.iter().enumerate() {
        match row.origin {
            SourceOrigin::Typed => groups.own.push(index),
            SourceOrigin::Organization => groups.organization.push(index),
            SourceOrigin::Popular => groups.suggested.push(index),
        }
    }
    groups
}

/// What a suggestion says before it is added.
pub(crate) const fn suggestion_reason(origin: SourceOrigin) -> &'static str {
    match origin {
        SourceOrigin::Popular => SUGGESTED_REASON,
        SourceOrigin::Typed | SourceOrigin::Organization => "",
    }
}

/// Whether the row is waiting on work in flight, so its status line shows a spinner.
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

/// The row's status line and its tone.
pub(crate) fn row_status(row: &SourceRow) -> (String, Tone) {
    match &row.state {
        SourceState::Suggested => (suggestion_reason(row.origin).to_owned(), Tone::Neutral),
        SourceState::Checking { .. } => (
            format!("Checking {}", row.source.url.identity()),
            Tone::Neutral,
        ),
        SourceState::Repository(preview) => (
            format!(
                "Repository · {}",
                library_size_label(preview_count(preview))
            ),
            Tone::Neutral,
        ),
        SourceState::Marketplace {
            marketplace,
            chosen,
            ..
        } => {
            let plugins = plugins_label(marketplace.catalog.plugins.len(), "Marketplace · ");
            let line = if chosen.is_empty() {
                plugins
            } else {
                format!("{plugins} · {} chosen", chosen.len())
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
        SourceState::Failed(message) => (message.clone(), Tone::Error),
    }
}

/// An added row's status: "Added · 14 items · study replaced", then where Undo replace stands.
fn added_status(items: usize, replaced: &[Replaced], undo: UndoReplace) -> (String, Tone) {
    let added = format!("Added · {}", items_label(items));
    let Some(replaced_words) = replaced_words(replaced) else {
        return (added, Tone::Success);
    };
    match (undo, undo_words(replaced, undo)) {
        (UndoReplace::Undoing, Some(words)) => (words, Tone::Neutral),
        (UndoReplace::Done, Some(words)) => (format!("{added} · {words}"), Tone::Success),
        (UndoReplace::Failed, Some(words)) => (words, Tone::Warning),
        _ => (format!("{added} · {replaced_words}"), Tone::Success),
    }
}

/// "1 item", "14 items".
fn items_label(count: usize) -> String {
    if count == 1 {
        "1 item".to_owned()
    } else {
        format!("{count} items")
    }
}

fn plugins_label(count: usize, prefix: &str) -> String {
    if count == 1 {
        format!("{prefix}1 plugin")
    } else {
        format!("{prefix}{count} plugins")
    }
}

/// How many skills, agents and commands a previewed repository would add.
pub(crate) fn preview_count(preview: &GitPreview) -> usize {
    preview
        .preview
        .members
        .iter()
        .filter(|member| member.preview.is_ok())
        .count()
}

/// The "Add 3 plugins" button for `count` chosen plugins.
pub(crate) fn add_plugins_label(count: usize) -> String {
    plugins_label(count, "Add ")
}

/// The most-installed repositories in the Kitling directory, by the installs of everything it
/// holds, leaving out those in `skip` (identities): at most `count`.
pub(crate) fn popular_sources(
    entries: &[Arc<DirectoryEntry>],
    skip: &[String],
    count: usize,
) -> Vec<ProposedSource> {
    let mut installs: BTreeMap<String, (u64, ProposedSource)> = BTreeMap::new();
    for entry in entries {
        let identity = entry.source.url.identity();
        let slot = installs.entry(identity).or_insert_with(|| {
            (
                0,
                ProposedSource {
                    url: entry.source.url.clone(),
                    reference: None,
                    path: None,
                },
            )
        });
        slot.0 = slot.0.saturating_add(entry.installs.unwrap_or_default());
    }
    let mut ranked: Vec<_> = installs
        .into_iter()
        .filter(|(identity, (total, _))| *total > 0 && !skip.contains(identity))
        .collect();
    ranked.sort_by(|(left_id, (left, _)), (right_id, (right, _))| {
        right.cmp(left).then_with(|| left_id.cmp(right_id))
    });
    ranked
        .into_iter()
        .take(count)
        .map(|(_, (_, source))| source)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routes::library::library_session_controller::one_click::{InstallEnd, Replaced};

    #[test]
    fn a_typed_address_gains_https_and_loses_a_trailing_slash() {
        assert_eq!(
            source_address(" github.com/acme/agent-plugins/ "),
            "https://github.com/acme/agent-plugins"
        );
        assert_eq!(
            source_address("https://gitlab.com/acme/tools"),
            "https://gitlab.com/acme/tools"
        );
        assert_eq!(
            source_address("ssh://git@github.com/acme/tools"),
            "ssh://git@github.com/acme/tools"
        );
        assert!(
            ProposedSource::parse(&source_address("github.com/acme/tools"), None, None).is_ok()
        );
    }

    #[test]
    fn popular_sources_rank_repositories_by_their_total_installs() {
        let entry = |repository: &str, folder: &str, installs| {
            let (owner, repo) = repository
                .split_once('/')
                .unwrap_or_else(|| panic!("expected owner/repo, got {repository}"));
            let url = format!("https://github.com/{repository}");
            Arc::new(DirectoryEntry {
                kind: runtime::discovery::EntryKind::Skill,
                name: folder.to_owned(),
                source: ProposedSource::parse(&url, None, Some(folder)).unwrap_or_else(|error| {
                    panic!("{error}");
                }),
                owner: owner.to_owned(),
                repository: repo.to_owned(),
                description: String::new(),
                updated: None,
                created: None,
                licence: None,
                installs: Some(installs),
                stars: 0,
                active_weeks: 0,
                skills: None,
                maker: false,
                collected: chrono::NaiveDate::from_ymd_opt(2026, 11, 7)
                    .unwrap_or_else(|| panic!("valid date")),
            })
        };
        let entries = [
            entry("small/one", "skills/a", 10),
            entry("big/skills", "skills/a", 60),
            entry("big/skills", "skills/b", 60),
            entry("mid/skills", "skills/a", 100),
            entry("added/already", "skills/a", 1_000),
        ];
        let picked = popular_sources(&entries, &["github.com/added/already".to_owned()], 2);
        let names: Vec<_> = picked
            .iter()
            .map(|source| source.url.short_name())
            .collect();
        assert_eq!(names, ["big/skills", "mid/skills"]);
        assert!(
            picked.iter().all(|source| source.path.is_none()),
            "the whole repository"
        );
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

    /// While it installs, a row says what it adds; once added, how many items and which of the
    /// person's own Replace replaced, with Undo replace. Each status is words with an icon,
    /// never colour alone.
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
            (
                "Added · 14 items · study replaced".to_owned(),
                Tone::Success
            )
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
        assert_eq!(row_status(&plain).0, "Added · 1 item");
        assert_eq!(row_action(&plain.state), None, "nothing to undo");
    }

    /// Undo replace runs in place: busy while it runs, then says the person's own is back, or
    /// why not with Undo replace again.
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
                "Added · 14 items · your study is back".to_owned(),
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

    /// Closing the questions adds nothing and the row says so, with Add… to answer them again;
    /// a failure says why, with Try again. Either can also be removed from the list; a row that
    /// added something, or is still busy, cannot.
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
            "Added · 3 items",
            "one plugin added is added"
        );
        assert!(!removable(&some.state), "what was added stays listed");
        assert!(!removable(&SourceState::Checking { add: true }));
    }

    fn source(address: &str) -> ProposedSource {
        ProposedSource::parse(address, None, None).unwrap_or_else(|error| panic!("{error}"))
    }

    /// Typing an address already listed further down brings that row to the top, under the
    /// field, so its progress shows where the person is looking.
    #[test]
    fn a_typed_address_always_lands_at_the_top() {
        let mut rows = vec![
            SourceRow::new(source("https://github.com/acme/one"), SourceOrigin::Popular),
            SourceRow::new(source("https://github.com/acme/two"), SourceOrigin::Popular),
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

    /// Suggestions and organization finds sit apart from the person's own sources, and one
    /// they type joins their own.
    #[test]
    fn suggestions_are_grouped_apart_from_typed_sources() {
        let mut rows = vec![
            SourceRow::new(source("https://github.com/acme/one"), SourceOrigin::Popular),
            SourceRow::new(source("https://github.com/acme/two"), SourceOrigin::Popular),
            SourceRow::new(
                source("https://github.com/team/plugins"),
                SourceOrigin::Organization,
            ),
        ];
        assert_eq!(
            group_rows(&rows),
            RowGroups {
                own: vec![],
                organization: vec![2],
                suggested: vec![0, 1],
            }
        );
        bring_to_top(&mut rows, source("https://github.com/acme/mine"));
        bring_to_top(&mut rows, source("https://github.com/acme/two"));
        bring_to_top(&mut rows, source("https://github.com/team/plugins"));
        let groups = group_rows(&rows);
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
        let row = SourceRow::new(source.clone(), SourceOrigin::Popular);
        assert_eq!(row_status(&row).0, "Popular in the Kitling directory");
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
        assert!(!is_busy(&SourceState::Failed("offline".to_owned())));
    }
}
