//! Copy for a source's status: an icon and a few words, never a sentence, with one action.
//!
//! A git source is named by owner/repository, never by a name it declares; a marketplace plugin
//! by its plugin name, with its marketplace in the list's muted line.

use super::sources_state::{SourceActionFailure, SourceCondition, SourcesState};
use crate::features::relative_time::{AgoStyle, ago};
use crate::routes::discover::install::install_sheet_presenters::{OFFLINE, TRY_AGAIN};
use crate::routes::settings::sources_settings::action_failed_line;
use domain::trust::visible_text;
use domain::upstream::UpstreamSourceKind;
use engine::marketplace::{LossyReason, lossy_reason_of};
use engine::upstream::{FollowState, UpstreamSourceStatus};

pub(crate) const CHECKING: &str = "Checking";
pub(crate) const COULDNT_CHECK: &str = "Couldn't check";
pub(crate) const UPDATE_AVAILABLE: &str = "Update available";
pub(crate) const SHOW: &str = "Show";

pub(crate) fn update_notice(
    source: &str,
    notice: &runtime::sources::UpdateNotice,
) -> (String, String) {
    use runtime::sources::UpdateNotice;
    match notice {
        UpdateNotice::Available => (UPDATE_AVAILABLE.to_owned(), visible_text(source)),
        UpdateNotice::NeedsApproval => (
            format!("Updated {}", visible_text(source)),
            "One of its skills wants more tools".to_owned(),
        ),
    }
}

/// What the count of sources waiting for a decision says, after "Settings" or "Sources".
pub(crate) fn waiting_label(count: usize) -> Option<String> {
    match count {
        0 => None,
        1 => Some("1 source needs attention".to_owned()),
        count => Some(format!("{count} sources need attention")),
    }
}

pub(crate) const UPDATE: &str = "Update";
/// What a busy Update says to `VoiceOver`.
pub(crate) const UPDATING: &str = "Updating";
pub(crate) const STOP_UPDATES: &str = "Stop updates";
pub(crate) const CHANGE_SOURCE_FOLDER: &str = "Change source folder";
pub(crate) const CHECK_NOW: &str = "Check now";
pub(crate) const SHOW_SOURCE: &str = "Show source";
pub(crate) const PAUSE_UPDATES: &str = "Pause updates";
pub(crate) const RESUME_UPDATES: &str = "Resume updates";
pub(crate) const UPDATES_PAUSED: &str = "Updates paused";
pub(crate) const UPDATES_STOPPED: &str = "Updates stopped";
pub(crate) const OPEN_MARKETPLACE: &str = "Open marketplace";
pub(crate) const SEE_CURRENT_PLUGINS: &str = "See what's there now";
/// What a busy Open marketplace says to `VoiceOver` while the catalog is read.
pub(crate) const OPENING_MARKETPLACE: &str = "Opening marketplace";

pub(crate) const ADD_NEW_MEMBERS: &str = "Add";
pub(crate) const SKIP_NEW_MEMBERS: &str = "Skip";

fn new_members_place(kind: &UpstreamSourceKind) -> String {
    match kind {
        UpstreamSourceKind::Marketplace { catalog, .. } => visible_text(&catalog.url.short_name()),
        kind => visible_text(&kind.short_name()),
    }
}

pub(crate) fn new_members_status(count: usize, kind: &UpstreamSourceKind) -> String {
    let place = new_members_place(kind);
    match count {
        1 => format!("1 new skill in {place}"),
        count => format!("{count} new skills in {place}"),
    }
}

/// An Add or Skip button's name for `VoiceOver`, which says what it acts on: "Add 2 new skills
/// in acme/team-plugins".
pub(crate) fn new_members_action_label(action: SourceAction, status: &str) -> String {
    format!("{} {status}", action.label())
}

pub(crate) fn checked_ago(checked_at_ms: i64, now_ms: i64) -> String {
    if checked_at_ms <= 0 {
        OFFLINE.to_owned()
    } else {
        format!("Checked {}", ago(checked_at_ms, now_ms, AgoStyle::Short))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SourceAction {
    Update,
    TryAgain,
    ChangeSourceFolder,
    OpenMarketplace,
    /// Opens the marketplace a plugin was taken out of, on the plugins it has now.
    SeeCurrentPlugins,
    AddNewMembers,
    /// Never offers the source's new skills again on this machine.
    SkipNewMembers,
}

impl SourceAction {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Update => UPDATE,
            Self::TryAgain => TRY_AGAIN,
            Self::ChangeSourceFolder => CHANGE_SOURCE_FOLDER,
            Self::OpenMarketplace => OPEN_MARKETPLACE,
            Self::SeeCurrentPlugins => SEE_CURRENT_PLUGINS,
            Self::AddNewMembers => ADD_NEW_MEMBERS,
            Self::SkipNewMembers => SKIP_NEW_MEMBERS,
        }
    }

    /// Whether it opens Discover on the source's marketplace.
    pub(crate) const fn opens_marketplace(self) -> bool {
        matches!(self, Self::OpenMarketplace | Self::SeeCurrentPlugins)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SourceLine {
    pub(crate) text: String,
    pub(crate) mark: &'static str,
    pub(crate) status: String,
    pub(crate) title: String,
    pub(crate) name: String,
    pub(crate) detail: String,
    pub(crate) flagged: bool,
    pub(crate) busy: bool,
    pub(crate) action: Option<SourceAction>,
    pub(crate) secondary: Option<SourceAction>,
    pub(crate) failure: Option<&'static str>,
    pub(crate) note: Option<&'static str>,
}

pub(crate) const SEE_CHANGES: &str = "See changes";

pub(crate) fn source_name(kind: &UpstreamSourceKind) -> String {
    match kind {
        UpstreamSourceKind::KitlingCatalog { .. } => "Kitling pick".to_owned(),
        UpstreamSourceKind::Marketplace { plugin, .. } => {
            format!("From plugin {}", visible_text(plugin.as_str()))
        }
        UpstreamSourceKind::Git { .. } => visible_text(&kind.short_name()),
    }
}

pub(crate) fn list_name(kind: &UpstreamSourceKind) -> String {
    match kind {
        UpstreamSourceKind::Marketplace { plugin, .. } => visible_text(plugin.as_str()),
        kind => visible_text(&kind.short_name()),
    }
}

pub(crate) const PLUGIN_MOVED: &str = "Plugin moved";

pub(crate) fn source_line(
    kind: &UpstreamSourceKind,
    condition: &SourceCondition,
    now_ms: i64,
) -> SourceLine {
    let git = matches!(kind, UpstreamSourceKind::Git { .. });
    let mut page_status = None;
    let mut secondary = None;
    let (mark, status, busy, action) = match condition {
        SourceCondition::Checking => ("", CHECKING.to_owned(), true, None),
        SourceCondition::UpdateAvailable => (
            "",
            UPDATE_AVAILABLE.to_owned(),
            false,
            Some(SourceAction::Update),
        ),
        SourceCondition::NewMembers { count } => {
            secondary = Some(SourceAction::SkipNewMembers);
            (
                "",
                new_members_status(*count, kind),
                false,
                Some(SourceAction::AddNewMembers),
            )
        }
        SourceCondition::FolderMoved => (
            "⚑ ",
            "Folder moved".to_owned(),
            false,
            git.then_some(SourceAction::ChangeSourceFolder),
        ),
        SourceCondition::NotOffered => (
            "⚑ ",
            format!("No longer offered by {}", new_members_place(kind)),
            false,
            Some(SourceAction::SeeCurrentPlugins),
        ),
        SourceCondition::Unavailable => (
            "⚑ ",
            "Unavailable".to_owned(),
            false,
            Some(SourceAction::TryAgain),
        ),
        SourceCondition::Moved { .. } => (
            "⚑ ",
            PLUGIN_MOVED.to_owned(),
            false,
            Some(SourceAction::OpenMarketplace),
        ),
        SourceCondition::Offline { checked_at_ms } => (
            "",
            checked_ago(*checked_at_ms, now_ms),
            false,
            Some(SourceAction::TryAgain),
        ),
        SourceCondition::Paused => {
            page_status = Some(UPDATES_PAUSED);
            ("‖ ", "Paused".to_owned(), false, None)
        }
        SourceCondition::UpToDate => ("✓ ", "Up to date".to_owned(), false, None),
        SourceCondition::NotChecked => ("", "Not checked".to_owned(), false, None),
    };
    let detail = match (kind, condition) {
        // The row's title is the repository, so its new skills need no "in acme/skills"; a
        // plugin's row names the marketplace they are in, once.
        (
            UpstreamSourceKind::Marketplace { .. },
            SourceCondition::NewMembers { .. } | SourceCondition::NotOffered,
        ) => status.clone(),
        (_, SourceCondition::NewMembers { count: 1 }) => "1 new skill".to_owned(),
        (_, SourceCondition::NewMembers { count }) => format!("{count} new skills"),
        (UpstreamSourceKind::Marketplace { catalog, .. }, _) => {
            format!("{status} ({})", visible_text(&catalog.url.short_name()))
        }
        _ => status.clone(),
    };
    // New skills name their place in the status, so the source's name is not said twice.
    let text = if secondary.is_some() {
        status.clone()
    } else {
        format!(
            "{mark}{}: {}",
            source_name(kind),
            page_status.unwrap_or(status.as_str())
        )
    };
    let name = list_name(kind);
    SourceLine {
        text,
        mark,
        title: format!("{mark}{name}"),
        name,
        detail,
        status,
        flagged: mark == "⚑ ",
        busy,
        action,
        secondary,
        failure: None,
        note: None,
    }
}

pub(crate) fn source_name_line(kind: &UpstreamSourceKind) -> SourceLine {
    SourceLine {
        text: source_name(kind),
        mark: "",
        status: String::new(),
        title: list_name(kind),
        name: list_name(kind),
        detail: String::new(),
        flagged: false,
        busy: false,
        action: None,
        secondary: None,
        failure: None,
        note: None,
    }
}

pub(crate) const fn partly_works(reason: LossyReason) -> &'static str {
    match reason {
        LossyReason::UsesPluginFolder => "Partly works. Uses files from its plugin.",
        LossyReason::UsesOutsideFiles => "Partly works. Uses files outside its folder.",
    }
}

pub(crate) fn member_lossy_reason(resource: &domain::resource::Resource) -> Option<LossyReason> {
    lossy_reason_of([(
        resource.entrypoint_path.as_str(),
        resource.entrypoint_content.as_bytes(),
    )])
}

pub(crate) fn detail_source_line(
    status: &UpstreamSourceStatus,
    sources: &SourcesState,
    resource: &domain::resource::Resource,
    now_ms: i64,
) -> SourceLine {
    let condition = sources.member_condition(status, &resource.id);
    // The banner offers Use update for a member its update waits on; the line then names the
    // source only, so the update is said once.
    if condition == SourceCondition::UpdateAvailable
        && matches!(
            status.updates_of(&resource.id),
            Some(FollowState::UpdateWaiting(_))
        )
    {
        return source_name_line(&status.source.kind);
    }
    let mut line = source_line(&status.source.kind, &condition, now_ms);
    let failed = sources.action_failed_for(&status.source.id);
    if line.action == Some(SourceAction::AddNewMembers) {
        line.busy = sources.is_updating(&status.source.id);
    }
    if line.action.is_some_and(SourceAction::opens_marketplace) {
        line.busy |= sources.is_opening_marketplace(&status.source.id);
        line.failure = (failed == Some(SourceActionFailure::OpenMarketplace))
            .then(|| action_failed_line(SourceActionFailure::OpenMarketplace));
    }
    if matches!(status.source.kind, UpstreamSourceKind::Marketplace { .. }) {
        line.note = member_lossy_reason(resource).map(partly_works);
    }
    // Use folder closed its sheet; a move that changed nothing says so here. Add or Skip on new
    // skills that changed nothing says so here too.
    if let Some(
        failed @ (SourceActionFailure::ChangeFolder
        | SourceActionFailure::AddNewMembers
        | SourceActionFailure::SkipNewMembers),
    ) = failed
    {
        line.failure = Some(action_failed_line(failed));
    }
    line
}

pub(crate) fn stopped_line(source: &str) -> SourceLine {
    SourceLine {
        text: format!("{}: {UPDATES_STOPPED}", visible_text(source)),
        mark: "",
        status: UPDATES_STOPPED.to_owned(),
        title: visible_text(source),
        name: visible_text(source),
        detail: UPDATES_STOPPED.to_owned(),
        flagged: false,
        busy: false,
        action: None,
        secondary: None,
        failure: None,
        note: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use domain::upstream::{ProposedSource, UpstreamName};

    #[test]
    fn new_skills_say_how_many_and_where() {
        let git = ProposedSource::parse("https://github.com/acme/team-plugins", None, None)
            .unwrap_or_else(|error| panic!("{error}"))
            .kind();
        let one = source_line(&git, &SourceCondition::NewMembers { count: 1 }, 0);
        assert_eq!(one.text, "1 new skill in acme/team-plugins");
        assert_eq!(
            one.detail, "1 new skill",
            "the row's title names the repository"
        );
        assert_eq!(one.action, Some(SourceAction::AddNewMembers));
        assert_eq!(one.secondary, Some(SourceAction::SkipNewMembers));
        assert_eq!(
            source_line(&git, &SourceCondition::NewMembers { count: 3 }, 0).status,
            "3 new skills in acme/team-plugins"
        );
        assert_eq!(
            new_members_action_label(SourceAction::SkipNewMembers, &one.status),
            "Skip 1 new skill in acme/team-plugins"
        );
    }

    #[test]
    fn status_lines_are_a_few_words_and_never_claim_safety() {
        let git = ProposedSource::parse("https://github.com/acme/agent-skills", None, None)
            .unwrap_or_else(|error| panic!("{error}"))
            .kind();
        assert_eq!(
            source_line(&git, &SourceCondition::UpToDate, 0).text,
            "✓ acme/agent-skills: Up to date"
        );
        let update = source_line(&git, &SourceCondition::UpdateAvailable, 0);
        assert_eq!(update.action, Some(SourceAction::Update));
        assert_eq!(
            source_line(&git, &SourceCondition::FolderMoved, 0).action,
            Some(SourceAction::ChangeSourceFolder)
        );
        assert_eq!(
            source_line(
                &git,
                &SourceCondition::Offline { checked_at_ms: 0 },
                2 * 60 * 60 * 1000
            )
            .text,
            "acme/agent-skills: Offline",
            "no check ever reached it"
        );
        assert_eq!(
            source_line(
                &git,
                &SourceCondition::Offline {
                    checked_at_ms: 60 * 60 * 1000
                },
                3 * 60 * 60 * 1000
            )
            .text,
            "acme/agent-skills: Checked 2h ago"
        );
        let paused = source_line(&git, &SourceCondition::Paused, 0);
        assert_eq!(paused.text, "‖ acme/agent-skills: Updates paused");
        assert_eq!((paused.mark, paused.status.as_str()), ("‖ ", "Paused"));
        assert_eq!(
            stopped_line("acme/agent-skills").text,
            "acme/agent-skills: Updates stopped"
        );
        assert_eq!(
            source_line(&git, &SourceCondition::NotChecked, 0).text,
            "acme/agent-skills: Not checked",
            "never checked claims nothing"
        );
        assert_eq!(
            source_line(&git, &SourceCondition::Checking, 0).text,
            "acme/agent-skills: Checking"
        );
        let pick = UpstreamSourceKind::KitlingCatalog {
            entry: UpstreamName::parse("notes").unwrap_or_else(|error| panic!("{error}")),
        };
        assert_eq!(
            source_line(&pick, &SourceCondition::UpToDate, 0).text,
            "✓ Kitling pick: Up to date"
        );
        for condition in [
            SourceCondition::Checking,
            SourceCondition::UpdateAvailable,
            SourceCondition::FolderMoved,
            SourceCondition::Unavailable,
            SourceCondition::UpToDate,
            SourceCondition::Paused,
        ] {
            let line = source_line(&git, &condition, 0);
            assert!(line.text.split_whitespace().count() <= 8, "{}", line.text);
            for word in ["safe", "verified"] {
                assert!(!line.text.to_lowercase().contains(word));
            }
            assert!(
                !line.text.contains("source check"),
                "native observation owns that phrase"
            );
        }
    }

    #[test]
    fn a_plugin_is_named_by_the_plugin_and_says_where_it_moved() {
        let source = |url: &str| {
            ProposedSource::parse(url, None, None).unwrap_or_else(|error| panic!("{error}"))
        };
        let plugin = UpstreamSourceKind::Marketplace {
            catalog: source("https://github.com/acme/plugins"),
            plugin: UpstreamName::parse("release-tools").unwrap_or_else(|error| panic!("{error}")),
            location: source("https://github.com/acme/plugins"),
            definition: None,
        };
        let gone = source_line(&plugin, &SourceCondition::NotOffered, 0);
        assert_eq!(gone.title, "⚑ release-tools");
        assert_eq!(
            gone.detail, "No longer offered by acme/plugins",
            "the marketplace is named once"
        );
        assert_eq!(gone.action, Some(SourceAction::SeeCurrentPlugins));
        assert_eq!(
            source_line(&plugin, &SourceCondition::Unavailable, 0).action,
            Some(SourceAction::TryAgain),
            "one that can't be reached is tried again"
        );
        let line = source_line(&plugin, &SourceCondition::UpToDate, 0);
        assert_eq!(line.title, "✓ release-tools");
        assert_eq!(line.detail, "Up to date (acme/plugins)");
        assert!(
            !format!("{} {}", line.title, line.detail).contains("Marketplace"),
            "no pill: the muted line already names the marketplace"
        );
        assert_eq!(line.status, "Up to date", "the status stays as it is");
        assert_eq!(line.text, "✓ From plugin release-tools: Up to date");
        assert_eq!(list_name(&plugin), "release-tools");
        let moved = source_line(
            &plugin,
            &SourceCondition::Moved {
                to: "github.com/other/tools".into(),
            },
            0,
        );
        assert_eq!(moved.text, "⚑ From plugin release-tools: Plugin moved");
        assert!(moved.flagged);
        assert_eq!(moved.action, Some(SourceAction::OpenMarketplace));
        assert!(moved.text.split_whitespace().count() <= 8, "{}", moved.text);
        let git = source("https://github.com/acme/skills").kind();
        let line = source_line(&git, &SourceCondition::UpToDate, 0);
        assert_eq!(
            (line.title.as_str(), line.detail.as_str()),
            ("✓ acme/skills", "Up to date")
        );
    }

    #[test]
    fn a_row_is_named_without_its_mark() {
        let source = |url: &str| {
            ProposedSource::parse(url, None, None).unwrap_or_else(|error| panic!("{error}"))
        };
        let git = source("https://github.com/acme/skills").kind();
        let up_to_date = source_line(&git, &SourceCondition::UpToDate, 0);
        assert_eq!(up_to_date.title, "✓ acme/skills");
        assert_eq!(up_to_date.name, "acme/skills");
        assert!(!up_to_date.name.contains('✓'));
        let plugin = UpstreamSourceKind::Marketplace {
            catalog: source("https://github.com/acme/plugins"),
            plugin: UpstreamName::parse("release-tools").unwrap_or_else(|error| panic!("{error}")),
            location: source("https://github.com/acme/plugins"),
            definition: None,
        };
        for condition in [
            SourceCondition::UpToDate,
            SourceCondition::Unavailable,
            SourceCondition::Paused,
            SourceCondition::Moved {
                to: "github.com/other/tools".into(),
            },
        ] {
            let line = source_line(&plugin, &condition, 0);
            assert_eq!(line.name, "release-tools", "{condition:?}");
            assert_eq!(line.name, list_name(&plugin));
        }
        assert_eq!(source_name_line(&plugin).name, "release-tools");
        assert_eq!(stopped_line("acme/skills").name, "acme/skills");
    }

    #[test]
    fn a_member_using_its_plugin_folder_partly_works() {
        let detail = |content: &str| {
            desktop_app::resource_test_support::test_resource_detail("notes", "r1", content)
        };
        let lossy = detail("Run ${CLAUDE_PLUGIN_ROOT}/scripts/notes.sh");
        assert_eq!(
            member_lossy_reason(&lossy.resource).map(partly_works),
            Some("Partly works. Uses files from its plugin.")
        );
        assert_eq!(member_lossy_reason(&detail("# Notes\n").resource), None);
    }
}
