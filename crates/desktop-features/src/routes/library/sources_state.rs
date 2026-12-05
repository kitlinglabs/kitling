//! The window's view of the Library's upstream sources: the list with each source's last update
//! check, and which checks are running. Settings → Sources, the Library's rows, and the
//! Resource page's source line observe this entity; the Library session controller fills it
//! from the Library's query store.

use desktop_app::query_state::{QueryLoadState, QuerySnapshot};
use domain::identifiers::{ResourceId, UpstreamSourceId};
use domain::upstream::UpstreamSourceKind;
use engine::upstream::{UpdateCheckErrorKind, UpstreamSourceStatus};
use gpui::{Context, Entity, Subscription};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

/// How the list last loaded.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum SourcesLoad {
    #[default]
    NotLoaded,
    Ready,
    /// The last read failed; the last list stays.
    Failed,
}

/// What a source's status line says (design S4a, S8a).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SourceCondition {
    /// A check is running.
    Checking,
    /// An update waits for review.
    UpdateAvailable,
    /// The source holds skills it does not follow yet, and nothing it follows changed: Add or
    /// Skip.
    NewMembers { count: usize },
    /// The source folder is gone upstream.
    FolderMoved,
    /// The source cannot be reached for another reason.
    Unavailable,
    /// The marketplace catalog moved the plugin to another repository or host (its
    /// identity); nothing was fetched from there. Unavailable until installed again.
    Moved { to: String },
    /// The last check was offline; a check last reached the source at this time (`0`: never).
    Offline { checked_at_ms: i64 },
    /// The user paused updates from this source on this machine.
    Paused,
    /// Nothing new at the last check.
    UpToDate,
    /// Never checked.
    NotChecked,
}

/// Whether Settings › Sources lists `status`: git sources and marketplace plugins (Kitling
/// picks are not listed there).
pub(crate) const fn listed_in_settings(status: &UpstreamSourceStatus) -> bool {
    !matches!(
        status.source.kind,
        UpstreamSourceKind::KitlingCatalog { .. }
    )
}

/// Whether `statuses` follow the plugin source `kind` ([`SourcesState::has_plugin`]): the same
/// plugin, or one read from the same repository and folder through another catalog, not found
/// moved by its last check.
pub(crate) fn follows_plugin(statuses: &[UpstreamSourceStatus], kind: &UpstreamSourceKind) -> bool {
    statuses.iter().any(|status| {
        status.source.kind.is_same_source(kind)
            && status
                .last_check
                .as_ref()
                .is_none_or(|check| check.moved_to().is_none())
    })
}

/// The condition of `status`, given whether a check of it is running.
pub(crate) fn condition(status: &UpstreamSourceStatus, checking: bool) -> SourceCondition {
    if checking {
        return SourceCondition::Checking;
    }
    let Some(check) = &status.last_check else {
        return SourceCondition::NotChecked;
    };
    if status.offered_changes().is_some() {
        return SourceCondition::UpdateAvailable;
    }
    if status.offered_update().is_some() && !status.new_members().is_empty() {
        return SourceCondition::NewMembers {
            count: status.new_members().len(),
        };
    }
    if check.paused {
        return SourceCondition::Paused;
    }
    match check.error_kind {
        Some(UpdateCheckErrorKind::FolderMissing) => SourceCondition::FolderMoved,
        Some(UpdateCheckErrorKind::Moved) => SourceCondition::Moved {
            to: check.moved_to().unwrap_or_default().to_owned(),
        },
        Some(UpdateCheckErrorKind::Unavailable) => SourceCondition::Unavailable,
        Some(UpdateCheckErrorKind::Offline) => SourceCondition::Offline {
            checked_at_ms: check.checked_at_ms,
        },
        None if check.checked_at_ms == 0 => SourceCondition::NotChecked,
        None => SourceCondition::UpToDate,
    }
}

/// A source action that changed nothing, for an inline line on its row (no toasts).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SourceActionFailure {
    StopUpdates,
    Remove,
    Pause,
    Resume,
    /// Open marketplace, the recovery of a moved plugin: its catalog could not be read.
    OpenMarketplace,
    /// Change source folder's Use folder: the folder could not be read or taken.
    ChangeFolder,
    /// Update: the offered update could not be read or applied.
    Update,
    /// Add on a source's new skills: they could not be read or installed.
    AddNewMembers,
    /// Skip on a source's new skills.
    SkipNewMembers,
}

/// One update check the user asked for, named to its timer and its answer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CheckRun(u64);

/// A running check: shown once it ran for 300 ms (design States: nothing shows for shorter
/// work). A check that is not running has no phase.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CheckPhase {
    Running(CheckRun),
    Shown(CheckRun),
}

impl CheckPhase {
    const fn run(self) -> CheckRun {
        match self {
            Self::Running(run) | Self::Shown(run) => run,
        }
    }
}

/// The window's sources, as the Library's query store last read them, with the checks and
/// actions this window runs on them.
#[derive(Default)]
pub(crate) struct SourcesState {
    /// Shared with the query store: a read every window shows is held once.
    statuses: Arc<Vec<UpstreamSourceStatus>>,
    /// Each member Resource's index in `statuses` (the first source that lists it), rebuilt with
    /// `statuses`, so every Library row finds its source without scanning them all.
    by_resource: HashMap<ResourceId, usize>,
    load: SourcesLoad,
    /// The check of every source, and the checks of one source each.
    all_check: Option<CheckPhase>,
    source_checks: BTreeMap<UpstreamSourceId, CheckPhase>,
    /// The last check run issued; kept across resets, so a run from before one never matches.
    runs: u64,
    /// The last check the user asked for failed as a whole (not one source); the list stays.
    check_failed: bool,
    /// The source whose last action failed, and which action.
    action_failed: Option<(UpstreamSourceId, SourceActionFailure)>,
    /// The moved plugin whose marketplace is being read (Open marketplace): one at a time.
    opening_marketplace: Option<UpstreamSourceId>,
    /// Sources whose Update runs, so a second press starts nothing.
    updating: Vec<UpstreamSourceId>,
    /// Counts changes to `statuses`, so a reader keyed on the list skips the notifies that
    /// change only checks and actions in flight.
    statuses_revision: u64,
    /// The Library's Skills by slug (and by their name's slug), whatever they came from, so
    /// Discover finds a skill the Library has with no source it follows (adopted from a harness
    /// folder, or written here): "In your Library".
    skills: HashMap<String, ResourceId>,
    /// The read `skills` was built from, so the same read shown again rebuilds nothing.
    skills_read: Option<Arc<Vec<engine::upstream::LibrarySkill>>>,
    /// The Library's eval runs, followed so a row and the details say when a skill's update
    /// waits on its check, and for how long (docs/evals-plan.md, E12).
    eval_runs: Option<(Entity<desktop_app::eval_runs::EvalRuns>, Subscription)>,
}

impl SourcesState {
    /// Every source, oldest first.
    pub(crate) fn statuses(&self) -> &[UpstreamSourceStatus] {
        &self.statuses
    }

    /// Follows the Library's eval runs: a check starting, moving on or ending redraws the rows
    /// and details that observe the sources.
    pub(crate) fn follow_eval_runs(
        &mut self,
        runs: Entity<desktop_app::eval_runs::EvalRuns>,
        cx: &mut Context<Self>,
    ) {
        let observed = cx.observe(&runs, |_, _, cx| cx.notify());
        self.eval_runs = Some((runs, observed));
        cx.notify();
    }

    /// The Library's eval runs, once followed.
    pub(crate) fn eval_runs(&self) -> Option<&Entity<desktop_app::eval_runs::EvalRuns>> {
        self.eval_runs.as_ref().map(|(runs, _)| runs)
    }

    /// Changes whenever [`Self::statuses`] does.
    pub(crate) const fn statuses_revision(&self) -> u64 {
        self.statuses_revision
    }

    /// The action that last failed on `source_id`, if any.
    pub(crate) fn action_failed_for(
        &self,
        source_id: &UpstreamSourceId,
    ) -> Option<SourceActionFailure> {
        self.action_failed
            .as_ref()
            .filter(|(failed, _)| failed == source_id)
            .map(|(_, action)| *action)
    }

    /// An action on `source_id` ended: `Some` names the action that changed nothing. Open
    /// marketplace ends only through [`Self::marketplace_open_ended`].
    pub(crate) fn action_ended(
        &mut self,
        source_id: UpstreamSourceId,
        failed: Option<SourceActionFailure>,
        cx: &mut Context<Self>,
    ) {
        self.action_failed = failed.map(|action| (source_id, action));
        cx.notify();
    }

    /// Open marketplace's read of `source_id` answered; `failed` names it on that source.
    pub(crate) fn marketplace_open_ended(
        &mut self,
        source_id: UpstreamSourceId,
        failed: bool,
        cx: &mut Context<Self>,
    ) {
        if self.opening_marketplace.as_ref() == Some(&source_id) {
            self.opening_marketplace = None;
        }
        let failed = failed.then_some(SourceActionFailure::OpenMarketplace);
        self.action_ended(source_id, failed, cx);
    }

    /// Starts Open marketplace for `source_id`; `false` while one is already being read, so a
    /// second press starts nothing.
    pub(crate) fn begin_open_marketplace(
        &mut self,
        source_id: &UpstreamSourceId,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.opening_marketplace.is_some() {
            return false;
        }
        self.opening_marketplace = Some(source_id.clone());
        if self
            .action_failed
            .as_ref()
            .is_some_and(|(failed, _)| failed == source_id)
        {
            self.action_failed = None;
        }
        cx.notify();
        true
    }

    /// Starts Update on `source_id`; `false` while one already runs.
    pub(crate) fn begin_update(
        &mut self,
        source_id: &UpstreamSourceId,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.updating.contains(source_id) {
            return false;
        }
        self.updating.push(source_id.clone());
        cx.notify();
        true
    }

    /// Update on `source_id` ended; `failed` says it changed nothing.
    pub(crate) fn update_ended(
        &mut self,
        source_id: UpstreamSourceId,
        failed: bool,
        cx: &mut Context<Self>,
    ) {
        self.updating.retain(|id| *id != source_id);
        self.action_ended(source_id, failed.then_some(SourceActionFailure::Update), cx);
    }

    /// Add or Skip on `source_id`'s new skills ended; `failed` names the one that changed
    /// nothing.
    pub(crate) fn new_members_ended(
        &mut self,
        source_id: UpstreamSourceId,
        failed: Option<SourceActionFailure>,
        cx: &mut Context<Self>,
    ) {
        self.updating.retain(|id| *id != source_id);
        self.action_ended(source_id, failed, cx);
    }

    /// Whether Update, Add or Skip runs on `source_id`.
    pub(crate) fn is_updating(&self, source_id: &UpstreamSourceId) -> bool {
        self.updating.contains(source_id)
    }

    /// Whether Open marketplace is reading `source_id`'s marketplace.
    pub(crate) fn is_opening_marketplace(&self, source_id: &UpstreamSourceId) -> bool {
        self.opening_marketplace.as_ref() == Some(source_id)
    }

    /// Whether the last check of every source failed as a whole.
    pub(crate) const fn check_failed(&self) -> bool {
        self.check_failed
    }

    /// Whether a check of every source runs.
    #[cfg(test)]
    pub(crate) const fn is_checking_all(&self) -> bool {
        self.all_check.is_some()
    }

    /// Whether a check of every source runs and has run long enough to show (300 ms).
    pub(crate) const fn shows_checking_all(&self) -> bool {
        matches!(self.all_check, Some(CheckPhase::Shown(_)))
    }

    pub(crate) const fn load(&self) -> SourcesLoad {
        self.load
    }

    /// Whether `source_id` is being checked.
    pub(crate) fn is_checking(&self, source_id: &UpstreamSourceId) -> bool {
        self.all_check.is_some() || self.source_checks.contains_key(source_id)
    }

    /// Whether a check of `source_id` has run long enough to show "Checking".
    pub(crate) fn shows_checking(&self, source_id: &UpstreamSourceId) -> bool {
        self.shows_checking_all()
            || matches!(
                self.source_checks.get(source_id),
                Some(CheckPhase::Shown(_))
            )
    }

    /// The condition of `status` now; a check shows only once it ran for 300 ms.
    pub(crate) fn condition_of(&self, status: &UpstreamSourceStatus) -> SourceCondition {
        condition(status, self.shows_checking(&status.source.id))
    }

    /// The condition of `status` for one member's page: an update that leaves the member's
    /// files alone is not offered there.
    pub(crate) fn member_condition(
        &self,
        status: &UpstreamSourceStatus,
        resource_id: &ResourceId,
    ) -> SourceCondition {
        match self.condition_of(status) {
            SourceCondition::UpdateAvailable if !status.offers_update_to(resource_id) => {
                SourceCondition::UpToDate
            }
            condition => condition,
        }
    }

    /// The source `resource_id` follows.
    pub(crate) fn for_resource(&self, resource_id: &ResourceId) -> Option<&UpstreamSourceStatus> {
        self.by_resource
            .get(resource_id)
            .and_then(|index| self.statuses.get(*index))
    }

    /// Replaces the list and its index of member Resources; the same read again changes
    /// nothing. Returns whether it replaced the list.
    fn set_statuses(&mut self, statuses: Arc<Vec<UpstreamSourceStatus>>) -> bool {
        if Arc::ptr_eq(&self.statuses, &statuses) {
            return false;
        }
        self.by_resource.clear();
        for (index, status) in statuses.iter().enumerate() {
            for member in &status.members {
                self.by_resource
                    .entry(member.resource_id.clone())
                    .or_insert(index);
            }
        }
        self.statuses = statuses;
        self.statuses_revision = self.statuses_revision.wrapping_add(1);
        true
    }

    /// A window's sources holding `statuses`, for tests.
    #[cfg(test)]
    pub(crate) fn with_statuses(statuses: Vec<UpstreamSourceStatus>) -> Self {
        let mut state = Self::default();
        state.set_statuses(Arc::new(statuses));
        state
    }

    /// A window's sources whose Library holds `skills`, for tests.
    #[cfg(test)]
    pub(crate) fn with_skills(skills: Vec<engine::upstream::LibrarySkill>) -> Self {
        let mut state = Self::default();
        state.set_skills(Arc::new(skills));
        state
    }

    /// Replaces the index of the Library's Skills: each by its slug and by its name's. The same
    /// read again changes nothing; returns whether it replaced the index.
    fn set_skills(&mut self, skills: Arc<Vec<engine::upstream::LibrarySkill>>) -> bool {
        if self
            .skills_read
            .as_ref()
            .is_some_and(|read| Arc::ptr_eq(read, &skills))
        {
            return false;
        }
        self.skills.clear();
        for skill in skills.iter() {
            let by_name = domain::resource::slugify(&skill.name);
            self.skills
                .entry(by_name.as_str().to_owned())
                .or_insert_with(|| skill.resource_id.clone());
            self.skills
                .entry(skill.slug.clone())
                .or_insert_with(|| skill.resource_id.clone());
        }
        self.skills_read = Some(skills);
        true
    }

    /// "From plugin release-tools" for a Resource that came from a marketplace plugin, for its
    /// row in the Library.
    pub(crate) fn plugin_line(&self, resource_id: &ResourceId) -> Option<String> {
        self.for_resource(resource_id)
            .filter(|status| matches!(status.source.kind, UpstreamSourceKind::Marketplace { .. }))
            .map(|status| super::source_presenters::source_name(&status.source.kind))
    }

    /// A Resource's row line about its source: "From plugin grepika" for a plugin member, then
    /// "Updates paused" or "Update available" when its updates wait, in words rather than a
    /// mark, or `update_check` instead when its update waits on its eval check ("Update waits:
    /// checking · about 4 min"). `None` for a Resource that follows no source, or a git member
    /// following as usual.
    pub(crate) fn row_line(
        &self,
        resource_id: &ResourceId,
        update_check: Option<String>,
    ) -> Option<String> {
        use crate::routes::resources::resource_presenters::{UPDATE_AVAILABLE, UPDATES_PAUSED};
        let marker = self
            .for_resource(resource_id)
            .and_then(|status| status.updates_of(resource_id))
            .and_then(|state| match state {
                engine::upstream::FollowState::Following => None,
                engine::upstream::FollowState::Paused(_) => Some(UPDATES_PAUSED),
                engine::upstream::FollowState::UpdateWaiting(_) => Some(UPDATE_AVAILABLE),
            })
            .map(|marker| update_check.unwrap_or_else(|| marker.to_owned()));
        match (self.plugin_line(resource_id), marker) {
            (Some(plugin), Some(marker)) => Some(format!("{plugin} · {marker}")),
            (plugin, marker) => plugin.or(marker),
        }
    }

    /// Whether the Library has the Kitling pick `id`, for Discover's "✓ Added".
    pub(crate) fn has_pick(&self, id: &domain::upstream::UpstreamName) -> bool {
        self.statuses.iter().any(|status| {
            matches!(&status.source.kind, UpstreamSourceKind::KitlingCatalog { entry } if entry == id)
        })
    }

    /// Whether the Library has the plugin source `kind`, for Discover's "✓ Added": the same
    /// plugin, or one read from the same repository and folder through another catalog. A
    /// source its last check found moved to another repository does not count: installing the
    /// plugin again replaces it.
    pub(crate) fn has_plugin(&self, kind: &UpstreamSourceKind) -> bool {
        follows_plugin(&self.statuses, kind)
    }

    /// The Library's Skill a Discover entry named `name` is, by slug: one adopted from a harness
    /// folder or written here counts, which no source says. A name with no letter or digit
    /// matches nothing.
    pub(crate) fn library_skill(&self, name: &str) -> Option<&ResourceId> {
        if !domain::identifiers::ResourceSlug::follows_name(name) {
            return None;
        }
        self.skills.get(domain::resource::slugify(name).as_str())
    }

    /// Shows the Library's Skills as its query store read them.
    pub(crate) fn show_skills(
        &mut self,
        skills: Arc<Vec<engine::upstream::LibrarySkill>>,
        cx: &mut Context<Self>,
    ) {
        if self.set_skills(skills) {
            cx.notify();
        }
    }

    /// One source by id.
    pub(crate) fn status(&self, source_id: &UpstreamSourceId) -> Option<&UpstreamSourceStatus> {
        self.statuses
            .iter()
            .find(|status| &status.source.id == source_id)
    }

    /// Shows the sources as the Library's query store holds them: a read replaces the list (the
    /// same read again changes nothing), and a failed read keeps it.
    pub(crate) fn show(
        &mut self,
        snapshot: QuerySnapshot<Arc<Vec<UpstreamSourceStatus>>>,
        cx: &mut Context<Self>,
    ) {
        let current = snapshot.state == QueryLoadState::Ready;
        let replaced = snapshot
            .data
            .is_some_and(|statuses| self.set_statuses(statuses));
        if replaced && current {
            desktop_app::diagnostics::event(desktop_app::diagnostics::Milestone::SourcesCurrent);
        }
        let load = match snapshot.state {
            QueryLoadState::Failed | QueryLoadState::RefreshFailed => {
                if let Some(error) = &snapshot.error {
                    tracing::warn!(%error, "could not read the sources");
                }
                SourcesLoad::Failed
            }
            // Each holds a list: one read, perhaps being read again.
            QueryLoadState::Ready | QueryLoadState::Stale | QueryLoadState::Refreshing => {
                SourcesLoad::Ready
            }
            QueryLoadState::NeverLoaded | QueryLoadState::Loading => self.load,
        };
        if replaced || load != self.load {
            self.load = load;
            cx.notify();
        }
    }

    /// Takes a read of the list, as [`Self::show`] does; a failed read keeps the last list.
    #[cfg(test)]
    pub(crate) fn receive(
        &mut self,
        result: Result<Vec<UpstreamSourceStatus>, String>,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(statuses) => {
                self.set_statuses(Arc::new(statuses));
                self.load = SourcesLoad::Ready;
            }
            Err(error) => {
                tracing::warn!(%error, "could not read the sources");
                self.load = SourcesLoad::Failed;
            }
        }
        cx.notify();
    }

    /// Starts a check of `source_id`, or of every source for `None`: the run that names it to
    /// its timer and its answer. Refused while the same check runs.
    pub(crate) fn begin_check(
        &mut self,
        source_id: Option<&UpstreamSourceId>,
        cx: &mut Context<Self>,
    ) -> Option<CheckRun> {
        let refused = match source_id {
            None => self.all_check.is_some(),
            Some(source_id) => self.is_checking(source_id),
        };
        if refused {
            return None;
        }
        self.runs += 1;
        let run = CheckRun(self.runs);
        match source_id {
            None => {
                self.all_check = Some(CheckPhase::Running(run));
                self.check_failed = false;
            }
            Some(source_id) => {
                self.source_checks
                    .insert(source_id.clone(), CheckPhase::Running(run));
            }
        }
        cx.notify();
        Some(run)
    }

    /// The phase of the check `source_id` (`None`: of every source), if one runs.
    fn check_phase(&mut self, source_id: Option<&UpstreamSourceId>) -> Option<&mut CheckPhase> {
        match source_id {
            None => self.all_check.as_mut(),
            Some(source_id) => self.source_checks.get_mut(source_id),
        }
    }

    /// The check `run` of `source_id` (or of every source) still runs after 300 ms: it shows.
    /// Returns whether it began showing now; a run that ended, or was forgotten, shows nothing.
    pub(crate) fn reveal_check(
        &mut self,
        run: CheckRun,
        source_id: Option<&UpstreamSourceId>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(phase) = self.check_phase(source_id) else {
            return false;
        };
        if *phase != CheckPhase::Running(run) {
            return false;
        }
        *phase = CheckPhase::Shown(run);
        cx.notify();
        true
    }

    /// The check `run` finished; the list as it stands after it reaches every window through
    /// the Library's query store. A check that failed as a whole keeps the list and says
    /// "Couldn't check"; it is not a failed read of the list. The answer of a run that is not
    /// the current one (a reset forgot it) is dropped.
    pub(crate) fn finish_check(
        &mut self,
        run: CheckRun,
        source_id: Option<&UpstreamSourceId>,
        result: Result<(), String>,
        cx: &mut Context<Self>,
    ) {
        if self.check_phase(source_id).map(|phase| phase.run()) != Some(run) {
            return;
        }
        match source_id {
            None => self.all_check = None,
            Some(source_id) => {
                self.source_checks.remove(source_id);
            }
        }
        self.check_failed = match result {
            Ok(()) => false,
            Err(error) => {
                tracing::warn!(%error, "an update check failed");
                true
            }
        };
        cx.notify();
    }

    /// Forgets the list (a Library attached: a re-open, or the one switched to) until the
    /// attached Library's is shown. Running checks and Open marketplace stay: a re-open keeps
    /// them and their answers apply, and a switch already ended them
    /// ([`Self::library_switched`]).
    pub(crate) fn reset(&mut self, cx: &mut Context<Self>) {
        *self = Self {
            runs: self.runs,
            statuses_revision: self.statuses_revision.wrapping_add(1),
            all_check: self.all_check.take(),
            source_checks: std::mem::take(&mut self.source_checks),
            opening_marketplace: self.opening_marketplace.take(),
            ..Self::default()
        };
        cx.notify();
    }

    /// Another Library replaced this one in the window: its sources and running checks end
    /// here, whether or not the new Library opens, and late answers land on nothing.
    pub(crate) fn library_switched(&mut self, cx: &mut Context<Self>) {
        *self = Self {
            runs: self.runs,
            statuses_revision: self.statuses_revision.wrapping_add(1),
            ..Self::default()
        };
        cx.notify();
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use domain::identifiers::BundleDigest;
    use domain::upstream::{CommitId, ProposedSource, UpstreamPath, UpstreamPin, UpstreamSource};
    use engine::upstream::{UpstreamCheck, UpstreamMemberStatus};

    pub(crate) fn pin(fill: char) -> UpstreamPin {
        UpstreamPin {
            commit: CommitId::parse(&fill.to_string().repeat(40))
                .unwrap_or_else(|error| panic!("{error}")),
            upstream_digest: BundleDigest::try_new(format!(
                "sha256:{}",
                fill.to_string().repeat(64)
            ))
            .unwrap_or_else(|error| panic!("{error}")),
        }
    }

    /// A git source with one member, pinned at `a`, and its last check.
    pub(crate) fn status(check: Option<UpstreamCheck>) -> UpstreamSourceStatus {
        let kind = ProposedSource::parse("https://github.com/acme/skills", None, None)
            .unwrap_or_else(|error| panic!("{error}"))
            .kind();
        let resource_id = desktop_app::test_id::<ResourceId>("release-notes");
        UpstreamSourceStatus {
            identity: kind.identity(),
            source: UpstreamSource {
                id: desktop_app::test_id("source-1"),
                kind,
                pin: pin('a'),
                members: vec![domain::upstream::UpstreamMember {
                    resource_id: resource_id.clone(),
                    upstream_path: None,
                }],
            },
            members: vec![UpstreamMemberStatus {
                resource_id,
                name: "release-notes".into(),
                description: String::new(),
                kind: Some(domain::resource::ResourceKind::Skill),
                upstream_path: None,
                locally_modified: Some(false),
                updates: engine::upstream::FollowState::Following,
            }],
            last_check: check,
        }
    }

    pub(crate) fn check(
        available: Option<UpstreamPin>,
        error_kind: Option<UpdateCheckErrorKind>,
    ) -> UpstreamCheck {
        UpstreamCheck {
            checked_at_ms: 10,
            last_error: error_kind.map(|_| "unreachable".to_owned()),
            error_kind,
            changed_members: available
                .iter()
                .map(|_| desktop_app::test_id("release-notes"))
                .collect(),
            available,
            new_members: Vec::new(),
            notified_at_ms: None,
            paused: false,
        }
    }

    /// An update that only brings new skills offers Add and Skip, never Update (which would
    /// change nothing); one that also changes files is an update first.
    #[test]
    fn new_skills_alone_are_offered_as_new_skills() {
        let new = || {
            vec![
                UpstreamPath::parse("skills/ship-it").ok(),
                UpstreamPath::parse("skills/triage").ok(),
            ]
        };
        let mut only_new = check(Some(pin('a')), None);
        only_new.changed_members.clear();
        only_new.new_members = new();
        let mut changed_too = check(Some(pin('b')), None);
        changed_too.new_members = new();
        let sources = SourcesState::default();
        assert_eq!(
            sources.condition_of(&status(Some(only_new.clone()))),
            SourceCondition::NewMembers { count: 2 }
        );
        assert_eq!(
            sources.member_condition(
                &status(Some(only_new)),
                &desktop_app::test_id("release-notes")
            ),
            SourceCondition::NewMembers { count: 2 },
            "a member's page says so too"
        );
        assert_eq!(
            sources.condition_of(&status(Some(changed_too))),
            SourceCondition::UpdateAvailable
        );
    }

    /// A member the update leaves alone does not show "Update available" on its page.
    #[test]
    fn only_a_changed_member_shows_the_update() {
        let sources = SourcesState::default();
        let waiting = status(Some(check(Some(pin('b')), None)));
        assert_eq!(
            sources.member_condition(&waiting, &desktop_app::test_id("release-notes")),
            SourceCondition::UpdateAvailable
        );
        assert_eq!(
            sources.member_condition(&waiting, &desktop_app::test_id("other")),
            SourceCondition::UpToDate
        );
    }

    /// Each read replaces which source a Resource follows: a member found in one read is not found
    /// after a read that no longer lists it, and the first source that lists a member answers.
    #[gpui::test]
    fn each_read_replaces_which_source_a_resource_follows(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;
        let sources = cx.new(|_| SourcesState::default());
        let member = desktop_app::test_id::<ResourceId>("release-notes");
        let mut second = status(None);
        second.source.id = desktop_app::test_id("source-2");
        sources.update(cx, |sources, cx| {
            sources.receive(Ok(vec![status(None), second.clone()]), cx);
            let first: UpstreamSourceId = desktop_app::test_id("source-1");
            assert_eq!(
                sources.for_resource(&member).map(|found| &found.source.id),
                Some(&first),
                "the first source that lists it"
            );
            sources.receive(Ok(vec![second.clone()]), cx);
            assert_eq!(
                sources.for_resource(&member).map(|found| &found.source.id),
                Some(&second.source.id)
            );
            second.members.clear();
            sources.receive(Ok(vec![second]), cx);
            assert!(
                sources.for_resource(&member).is_none(),
                "no source lists it"
            );
        });
    }

    /// A check shows "Checking" only after 300 ms; a check that fails as a whole keeps the list
    /// and says so, apart from a failed read.
    #[gpui::test]
    fn a_check_shows_late_and_a_failed_check_keeps_the_list(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;
        let sources = cx.new(|_| SourcesState::default());
        let source_id: UpstreamSourceId = desktop_app::test_id("source-1");
        sources.update(cx, |sources, cx| {
            sources.receive(Ok(vec![status(Some(check(None, None)))]), cx);
            let run = sources
                .begin_check(None, cx)
                .unwrap_or_else(|| panic!("the check did not start"));
            assert!(
                sources.begin_check(None, cx).is_none(),
                "one check of every source at a time"
            );
            let shown = sources.statuses()[0].clone();
            assert_eq!(sources.condition_of(&shown), SourceCondition::UpToDate);
            assert!(!sources.shows_checking_all());
            assert!(sources.reveal_check(run, None, cx), "it begins showing");
            assert!(!sources.reveal_check(run, None, cx), "once");
            assert!(sources.shows_checking_all());
            assert_eq!(sources.condition_of(&shown), SourceCondition::Checking);
            sources.finish_check(run, None, Err("the Library closed".into()), cx);
            assert!(sources.check_failed());
            assert_eq!(sources.load(), SourcesLoad::Ready, "not a failed read");
            assert_eq!(sources.statuses().len(), 1, "the list stays");
            assert!(!sources.shows_checking(&source_id));
            let again = sources
                .begin_check(None, cx)
                .unwrap_or_else(|| panic!("the check did not start"));
            assert!(!sources.check_failed(), "a new check clears it");
            // The first check's timer, late: it does not reveal the second.
            assert!(!sources.reveal_check(run, None, cx));
            assert!(!sources.shows_checking_all());
            sources.finish_check(run, None, Err("late".into()), cx);
            assert!(
                sources.is_checking(&source_id),
                "an old answer ended the new check"
            );
            sources.finish_check(again, None, Ok(()), cx);
            // One source: revealed late too, and a reveal after it finished does nothing.
            let one = sources
                .begin_check(Some(&source_id), cx)
                .unwrap_or_else(|| panic!("the check did not start"));
            sources.finish_check(one, Some(&source_id), Ok(()), cx);
            assert!(!sources.reveal_check(one, Some(&source_id), cx));
            assert!(!sources.shows_checking(&source_id));
        });
    }

    /// Open marketplace reads one marketplace at a time and shows busy on its source until the
    /// read ends; a read that fails names the action on that source, and pressing it again
    /// clears the failure. A switch forgets a read in flight.
    #[gpui::test]
    fn open_marketplace_is_busy_once_and_names_its_failure(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;
        let sources = cx.new(|_| SourcesState::default());
        let source_id: UpstreamSourceId = desktop_app::test_id("source-1");
        sources.update(cx, |sources, cx| {
            assert!(!sources.is_opening_marketplace(&source_id));
            assert!(sources.begin_open_marketplace(&source_id, cx));
            assert!(sources.is_opening_marketplace(&source_id));
            assert!(
                !sources.begin_open_marketplace(&source_id, cx),
                "a double press starts one read"
            );
            sources.marketplace_open_ended(source_id.clone(), true, cx);
            assert!(!sources.is_opening_marketplace(&source_id));
            assert_eq!(
                sources.action_failed_for(&source_id),
                Some(SourceActionFailure::OpenMarketplace)
            );
            assert!(sources.begin_open_marketplace(&source_id, cx));
            assert_eq!(sources.action_failed_for(&source_id), None);
            sources.library_switched(cx);
            assert!(!sources.is_opening_marketplace(&source_id));
            assert!(sources.begin_open_marketplace(&source_id, cx));
        });
    }

    /// Only Open marketplace's own answer ends its read: Pause ending on the same source, or a
    /// re-open (whose read still answers), leaves it busy, so a second press starts nothing.
    #[gpui::test]
    fn open_marketplace_stays_busy_until_its_own_answer(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;
        let sources = cx.new(|_| SourcesState::default());
        let source_id: UpstreamSourceId = desktop_app::test_id("source-1");
        sources.update(cx, |sources, cx| {
            assert!(sources.begin_open_marketplace(&source_id, cx));
            sources.action_ended(source_id.clone(), None, cx);
            assert!(
                sources.is_opening_marketplace(&source_id),
                "Pause ending ended the read"
            );
            sources.reset(cx);
            assert!(
                !sources.begin_open_marketplace(&source_id, cx),
                "a re-open let a second read start"
            );
            sources.marketplace_open_ended(source_id.clone(), false, cx);
            assert!(!sources.is_opening_marketplace(&source_id));
        });
    }

    /// A check started for one Library and answering after the window switched to another is
    /// dropped: the new Library's list, and its own running check, stay.
    #[gpui::test]
    fn a_check_answering_after_a_switch_is_dropped(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;
        let sources = cx.new(|_| SourcesState::default());
        sources.update(cx, |sources, cx| {
            let old_run = sources
                .begin_check(None, cx)
                .unwrap_or_else(|| panic!("the check did not start"));
            // A switch: the checks end, then the new Library attaches.
            sources.library_switched(cx);
            sources.reset(cx);
            sources.receive(Ok(vec![status(None)]), cx);
            let new_run = sources
                .begin_check(None, cx)
                .unwrap_or_else(|| panic!("the new Library's own check did not start"));

            assert!(!sources.reveal_check(old_run, None, cx));
            assert!(
                !sources.shows_checking_all(),
                "a stale reveal shows nothing"
            );
            sources.finish_check(old_run, None, Err("offline".into()), cx);
            assert!(
                !sources.check_failed(),
                "a stale answer failed the new check"
            );
            assert!(
                sources.is_checking(&desktop_app::test_id("source-1")),
                "a stale finish ended the new Library's check"
            );
            sources.finish_check(new_run, None, Ok(()), cx);
            assert_eq!(sources.statuses().len(), 1, "a check keeps the list");
            assert!(!sources.is_checking(&desktop_app::test_id("source-1")));
        });
    }

    /// A paused source says so, and Check now on it shows it running.
    #[test]
    fn a_paused_source_says_so() {
        let mut paused = check(None, None);
        paused.paused = true;
        assert_eq!(
            condition(&status(Some(paused.clone())), false),
            SourceCondition::Paused
        );
        assert_eq!(
            condition(&status(Some(paused)), true),
            SourceCondition::Checking,
            "Check now on a paused source shows it running"
        );
    }

    /// A plugin its catalog moved shows where.
    #[test]
    fn a_moved_plugin_says_where() {
        let mut moved = check(None, Some(UpdateCheckErrorKind::Moved));
        moved.last_error = Some("github.com/other/tools".into());
        assert_eq!(
            condition(&status(Some(moved)), false),
            SourceCondition::Moved {
                to: "github.com/other/tools".into()
            }
        );
    }

    #[test]
    fn a_source_shows_its_condition() {
        assert_eq!(condition(&status(None), false), SourceCondition::NotChecked);
        assert_eq!(condition(&status(None), true), SourceCondition::Checking);
        assert_eq!(
            condition(&status(Some(check(Some(pin('b')), None))), false),
            SourceCondition::UpdateAvailable
        );
        assert_eq!(
            condition(&status(Some(check(Some(pin('a')), None))), false),
            SourceCondition::UpToDate,
            "the pinned digest is no update"
        );
        assert_eq!(
            condition(
                &status(Some(check(None, Some(UpdateCheckErrorKind::FolderMissing)))),
                false
            ),
            SourceCondition::FolderMoved
        );
        assert_eq!(
            condition(
                &status(Some(check(None, Some(UpdateCheckErrorKind::Offline)))),
                false
            ),
            SourceCondition::Offline { checked_at_ms: 10 }
        );
        // An update found before going offline is still offered.
        assert_eq!(
            condition(
                &status(Some(check(
                    Some(pin('b')),
                    Some(UpdateCheckErrorKind::Offline)
                ))),
                false
            ),
            SourceCondition::UpdateAvailable
        );
    }

    /// A member of a marketplace plugin names its plugin; a member of any other source, and a
    /// Resource with no source, name none.
    #[test]
    fn only_a_plugins_members_name_a_plugin() {
        let mut plugin = status(None);
        let member = plugin.members[0].resource_id.clone();
        let git = plugin.clone();
        let catalog =
            domain::upstream::ProposedSource::parse("https://github.com/acme/plugins", None, None)
                .unwrap_or_else(|error| panic!("{error}"));
        plugin.source.kind = UpstreamSourceKind::Marketplace {
            catalog: catalog.clone(),
            plugin: domain::upstream::UpstreamName::parse("release-tools")
                .unwrap_or_else(|error| panic!("{error}")),
            location: catalog,
            definition: None,
        };
        let state = SourcesState::with_statuses(vec![plugin]);
        assert_eq!(
            state.plugin_line(&member).as_deref(),
            Some("From plugin release-tools")
        );
        let state = SourcesState::with_statuses(vec![git]);
        assert_eq!(
            state.plugin_line(&member),
            None,
            "a git source is no plugin"
        );
        assert_eq!(SourcesState::default().plugin_line(&member), None);
    }

    /// A row says when its updates are paused or an update waits, in words after where it came
    /// from; a row that follows as usual says nothing more.
    #[test]
    fn a_row_line_names_paused_updates_and_a_waiting_update() {
        use engine::upstream::{FollowState, PauseReason, WaitingBecause};
        let mut git = status(None);
        let member = git.members[0].resource_id.clone();
        let line = |status: &UpstreamSourceStatus| {
            SourcesState::with_statuses(vec![status.clone()]).row_line(&member, None)
        };
        assert_eq!(line(&git), None);
        git.members[0].updates = FollowState::Paused(PauseReason::WentBack);
        assert_eq!(line(&git).as_deref(), Some("Updates paused"));
        git.members[0].updates = FollowState::UpdateWaiting(WaitingBecause::Edited);
        assert_eq!(line(&git).as_deref(), Some("Update available"));

        let mut plugin = git.clone();
        let catalog =
            domain::upstream::ProposedSource::parse("https://github.com/acme/plugins", None, None)
                .unwrap_or_else(|error| panic!("{error}"));
        plugin.source.kind = UpstreamSourceKind::Marketplace {
            catalog: catalog.clone(),
            plugin: domain::upstream::UpstreamName::parse("grepika")
                .unwrap_or_else(|error| panic!("{error}")),
            location: catalog,
            definition: None,
        };
        plugin.members[0].updates = FollowState::Paused(PauseReason::Chosen);
        assert_eq!(
            line(&plugin).as_deref(),
            Some("From plugin grepika · Updates paused")
        );
        plugin.members[0].updates = FollowState::Following;
        assert_eq!(line(&plugin).as_deref(), Some("From plugin grepika"));
    }
}
