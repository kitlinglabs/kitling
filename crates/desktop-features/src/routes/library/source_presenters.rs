//! Copy for a source's status (design spec S4a and S8a): an icon and a few words, never a
//! sentence, with at most one action. A git source is named by owner/repository, never by a
//! name it declares; a marketplace plugin by its plugin name ("From plugin release-tools" on its
//! Resource page), with its marketplace in the list's muted line.

use super::install_sheet_presenters::{OFFLINE, TRY_AGAIN};
use super::sources_state::{SourceActionFailure, SourceCondition, SourcesState};
use crate::features::relative_time::{AgoStyle, ago};
use crate::routes::settings::sources_settings::action_failed_line;
use domain::trust::visible_text;
use domain::upstream::UpstreamSourceKind;
use engine::marketplace::{LossyReason, lossy_reason_of};
use engine::upstream::{FollowState, UpstreamSourceStatus};

/// A source line while its update check runs.
pub(crate) const CHECKING: &str = "Checking";
/// The last check of every source failed as a whole.
pub(crate) const COULDNT_CHECK: &str = "Couldn't check";
/// A source line whose update waits for Update.
pub(crate) const UPDATE_AVAILABLE: &str = "Update available";
/// The button of a daily update's system notification, which shows the skill it is about.
pub(crate) const SHOW: &str = "Show";

/// What a daily update's system notification says: its title and body. "Update available"
/// names the source; an update that applied and left a permission waiting says so.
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

pub(crate) const UPDATE: &str = "Update";
pub(crate) const STOP_UPDATES: &str = "Stop updates";
pub(crate) const CHANGE_SOURCE_FOLDER: &str = "Change source folder";
pub(crate) const CHECK_FOR_UPDATES: &str = "Check for updates";
pub(crate) const CHECK_NOW: &str = "Check now";
pub(crate) const SHOW_SOURCE: &str = "Show source";
pub(crate) const PAUSE_UPDATES: &str = "Pause updates";
pub(crate) const RESUME_UPDATES: &str = "Resume updates";
pub(crate) const UPDATES_PAUSED: &str = "Updates paused";
pub(crate) const UPDATES_STOPPED: &str = "Updates stopped";
pub(crate) const OPEN_MARKETPLACE: &str = "Open marketplace";
/// What a busy Open marketplace says to `VoiceOver` while the catalog is read.
pub(crate) const OPENING_MARKETPLACE: &str = "Opening marketplace";

pub(crate) const ADD_NEW_MEMBERS: &str = "Add";
pub(crate) const SKIP_NEW_MEMBERS: &str = "Skip";

/// Where a source's new skills are: a plugin's marketplace, else the repository.
fn new_members_place(kind: &UpstreamSourceKind) -> String {
    match kind {
        UpstreamSourceKind::Marketplace { catalog, .. } => visible_text(&catalog.url.short_name()),
        kind => visible_text(&kind.short_name()),
    }
}

/// "2 new skills in acme/team-plugins": skills the source holds that it does not follow yet.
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

/// "Checked 2h ago" for an offline source a check last reached at `checked_at_ms`, or "Offline"
/// when none ever did (design States, Offline).
pub(crate) fn checked_ago(checked_at_ms: i64, now_ms: i64) -> String {
    if checked_at_ms <= 0 {
        OFFLINE.to_owned()
    } else {
        format!("Checked {}", ago(checked_at_ms, now_ms, AgoStyle::Short))
    }
}

/// What a source line's action does.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SourceAction {
    /// Applies the offered update.
    Update,
    TryAgain,
    ChangeSourceFolder,
    /// A moved plugin: opens Discover on its marketplace, to install it again through S2.
    OpenMarketplace,
    /// Installs the source's new skills.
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
            Self::AddNewMembers => ADD_NEW_MEMBERS,
            Self::SkipNewMembers => SKIP_NEW_MEMBERS,
        }
    }
}

/// One status line: its words ("✓ acme/skills · Up to date"), its mark and status alone, a
/// list row's title and muted line (Settings → Sources), whether it is a flag (⚑), and its
/// action.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SourceLine {
    pub(crate) text: String,
    pub(crate) mark: &'static str,
    pub(crate) status: String,
    /// A list row's title: the mark and the source's list name (a plugin's own name).
    pub(crate) title: String,
    /// A list row's accessible name: the list name alone. The mark is decoration; the status
    /// it stands for is already in `detail`.
    pub(crate) name: String,
    /// A list row's muted line: the status, and for a plugin its marketplace, so plugins of one
    /// repository can be told apart.
    pub(crate) detail: String,
    pub(crate) flagged: bool,
    pub(crate) busy: bool,
    pub(crate) action: Option<SourceAction>,
    /// A second action beside `action`: Skip beside Add.
    pub(crate) secondary: Option<SourceAction>,
    /// The action pressed from this line that changed nothing ("Couldn't open the
    /// marketplace"), shown under it.
    pub(crate) failure: Option<&'static str>,
    /// A plugin member that only partly works on its own ("Partly works · …"), shown under it.
    pub(crate) note: Option<&'static str>,
    /// See changes beside the line: what the last update changed, or the waiting update.
    pub(crate) see_changes: Option<SeeChanges>,
}

/// What See changes (an icon button named by its tooltip) opens in Version history (L5).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SeeChanges {
    /// The current version, which an update applied: what it changed.
    AppliedUpdate,
    /// The update waiting for the Resource: what it would change before it applies.
    WaitingUpdate,
}

/// See changes' tooltip and accessible name.
pub(crate) const SEE_CHANGES: &str = "See changes";

/// See changes on the line of a Resource whose current version came from its source (an
/// update applied, not the first install), unless the line already offers it for a waiting
/// update or names the source alone because the banner speaks for a waiting update.
pub(crate) const fn with_applied_update(
    mut line: SourceLine,
    head_from_source: bool,
    first_version: bool,
) -> SourceLine {
    let banner_speaks = line.status.is_empty();
    if line.see_changes.is_none() && !banner_speaks && head_from_source && !first_version {
        line.see_changes = Some(SeeChanges::AppliedUpdate);
    }
    line
}

/// The source's name on a status line: owner/repository, "Kitling pick" for a catalog entry,
/// or "From plugin release-tools" (S4a).
pub(crate) fn source_name(kind: &UpstreamSourceKind) -> String {
    match kind {
        UpstreamSourceKind::KitlingCatalog { .. } => "Kitling pick".to_owned(),
        UpstreamSourceKind::Marketplace { plugin, .. } => {
            format!("From plugin {}", visible_text(plugin.as_str()))
        }
        UpstreamSourceKind::Git { .. } => visible_text(&kind.short_name()),
    }
}

/// The source's name in a list and its Remove confirmation: a plugin's own name
/// (`release-tools`), else owner/repository.
pub(crate) fn list_name(kind: &UpstreamSourceKind) -> String {
    match kind {
        UpstreamSourceKind::Marketplace { plugin, .. } => visible_text(plugin.as_str()),
        kind => visible_text(&kind.short_name()),
    }
}

/// A plugin its catalog moved (S4a's "Folder moved" for a plugin): Open marketplace shows
/// where it went.
pub(crate) const PLUGIN_MOVED: &str = "Plugin moved";

/// The line for a source in `condition` (S4a).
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
        (UpstreamSourceKind::Marketplace { .. }, SourceCondition::NewMembers { .. }) => {
            status.clone()
        }
        (_, SourceCondition::NewMembers { count: 1 }) => "1 new skill".to_owned(),
        (_, SourceCondition::NewMembers { count }) => format!("{count} new skills"),
        (UpstreamSourceKind::Marketplace { catalog, .. }, _) => {
            format!("{status} · {}", visible_text(&catalog.url.short_name()))
        }
        _ => status.clone(),
    };
    // New skills name their place in the status, so the source's name is not said twice.
    let text = if secondary.is_some() {
        status.clone()
    } else {
        format!(
            "{mark}{} · {}",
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
        see_changes: None,
    }
}

/// A details page's Source line while its banner offers the update (Use update): only the
/// source's name, so "Update available" and an Update button are not said twice.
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
        see_changes: None,
    }
}

/// The note under a plugin member's line when it only partly works outside its plugin: the
/// plugin installs it as a Resource of its own, so `${CLAUDE_PLUGIN_ROOT}` and `../` reach
/// nothing.
pub(crate) const fn partly_works(reason: LossyReason) -> &'static str {
    match reason {
        LossyReason::UsesPluginFolder => "Partly works · Uses files from its plugin.",
        LossyReason::UsesOutsideFiles => "Partly works · Uses files outside its folder.",
    }
}

/// Whether the plugin member `resource` only partly works on its own, read from its main file
/// (the other files' text is not in its detail).
pub(crate) fn member_lossy_reason(resource: &domain::resource::Resource) -> Option<LossyReason> {
    lossy_reason_of([(
        resource.entrypoint_path.as_str(),
        resource.entrypoint_content.as_bytes(),
    )])
}

/// The source line on the details of `resource`, a member of `status`'s source: its condition,
/// what is in flight for it, and an action from it that changed nothing.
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
    // With Update automatically off the update waits for Update; See changes shows it first.
    if condition == SourceCondition::UpdateAvailable {
        line.see_changes = Some(SeeChanges::WaitingUpdate);
    }
    let failed = sources.action_failed_for(&status.source.id);
    if line.action == Some(SourceAction::AddNewMembers) {
        line.busy = sources.is_updating(&status.source.id);
    }
    if line.action == Some(SourceAction::OpenMarketplace) {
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

/// The line of a Resource that stopped following its source, named as its last update
/// recorded it (owner/repository): "acme/skills · Updates stopped".
pub(crate) fn stopped_line(source: &str) -> SourceLine {
    SourceLine {
        text: format!("{} · {UPDATES_STOPPED}", visible_text(source)),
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
        see_changes: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use domain::upstream::{ProposedSource, UpstreamName};

    /// New skills name where they are, once, with Add and Skip; the buttons' names say what
    /// they act on.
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

    /// See changes stands on the line once an update applied (not the first install), and
    /// keeps pointing at a waiting update; a line the banner speaks for has none.
    #[test]
    fn see_changes_follows_an_applied_or_waiting_update() {
        let pick = UpstreamSourceKind::KitlingCatalog {
            entry: UpstreamName::parse("notes").unwrap_or_else(|error| panic!("{error}")),
        };
        let up_to_date = || source_line(&pick, &SourceCondition::UpToDate, 0);
        assert_eq!(up_to_date().see_changes, None);
        assert_eq!(
            with_applied_update(up_to_date(), true, false).see_changes,
            Some(SeeChanges::AppliedUpdate)
        );
        assert_eq!(
            with_applied_update(up_to_date(), true, true).see_changes,
            None,
            "the first install changed nothing"
        );
        assert_eq!(
            with_applied_update(up_to_date(), false, false).see_changes,
            None,
            "an edit is not an update"
        );
        let mut waiting = source_line(&pick, &SourceCondition::UpdateAvailable, 0);
        waiting.see_changes = Some(SeeChanges::WaitingUpdate);
        assert_eq!(
            with_applied_update(waiting, true, false).see_changes,
            Some(SeeChanges::WaitingUpdate)
        );
        assert_eq!(
            with_applied_update(source_name_line(&pick), true, false).see_changes,
            None,
            "the banner offers See changes for its update"
        );
        assert_eq!(SEE_CHANGES, "See changes");
    }

    #[test]
    fn status_lines_are_a_few_words_and_never_claim_safety() {
        let git = ProposedSource::parse("https://github.com/acme/agent-skills", None, None)
            .unwrap_or_else(|error| panic!("{error}"))
            .kind();
        assert_eq!(
            source_line(&git, &SourceCondition::UpToDate, 0).text,
            "✓ acme/agent-skills · Up to date"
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
            "acme/agent-skills · Offline",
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
            "acme/agent-skills · Checked 2h ago"
        );
        let paused = source_line(&git, &SourceCondition::Paused, 0);
        assert_eq!(paused.text, "‖ acme/agent-skills · Updates paused");
        assert_eq!((paused.mark, paused.status.as_str()), ("‖ ", "Paused"));
        assert_eq!(
            stopped_line("acme/agent-skills").text,
            "acme/agent-skills · Updates stopped"
        );
        assert_eq!(
            source_line(&git, &SourceCondition::NotChecked, 0).text,
            "acme/agent-skills · Not checked",
            "never checked claims nothing"
        );
        assert_eq!(
            source_line(&git, &SourceCondition::Checking, 0).text,
            "acme/agent-skills · Checking"
        );
        let pick = UpstreamSourceKind::KitlingCatalog {
            entry: UpstreamName::parse("notes").unwrap_or_else(|error| panic!("{error}")),
        };
        assert_eq!(
            source_line(&pick, &SourceCondition::UpToDate, 0).text,
            "✓ Kitling pick · Up to date"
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

    /// A plugin's row is titled by the plugin, with its marketplace in the muted line and no
    /// pill; its Resource page says "From plugin"; a moved plugin says where,
    /// with Open marketplace as its one recovery.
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
        let line = source_line(&plugin, &SourceCondition::UpToDate, 0);
        assert_eq!(line.title, "✓ release-tools");
        assert_eq!(line.detail, "Up to date · acme/plugins");
        assert!(
            !format!("{} {}", line.title, line.detail).contains("Marketplace"),
            "no pill: the muted line already names the marketplace"
        );
        assert_eq!(line.status, "Up to date", "the status stays as it is");
        assert_eq!(line.text, "✓ From plugin release-tools · Up to date");
        assert_eq!(list_name(&plugin), "release-tools");
        let moved = source_line(
            &plugin,
            &SourceCondition::Moved {
                to: "github.com/other/tools".into(),
            },
            0,
        );
        assert_eq!(moved.text, "⚑ From plugin release-tools · Plugin moved");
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

    /// A row's accessible name is the source's list name alone: the mark (✓, ⚑, ‖) is drawn
    /// in its title but never read out, since the muted line already says the status.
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

    /// A plugin member naming its plugin's folder says it partly works, in one short line.
    #[test]
    fn a_member_using_its_plugin_folder_partly_works() {
        let detail = |content: &str| {
            desktop_app::resource_test_support::test_resource_detail("notes", "r1", content)
        };
        let lossy = detail("Run ${CLAUDE_PLUGIN_ROOT}/scripts/notes.sh");
        assert_eq!(
            member_lossy_reason(&lossy.resource).map(partly_works),
            Some("Partly works · Uses files from its plugin.")
        );
        assert_eq!(member_lossy_reason(&detail("# Notes\n").resource), None);
    }
}
