//! The window's view of the Library's upstream sources: the list with each source's last update
//! check, and which checks are running. Settings → Sources, the Library's rows, and the
//! Resource page's source line observe this entity; the Library session controller fills it
//! from the Library's query store.

use crate::routes::query_observation::Observed;
use domain::identifiers::{ResourceId, UpstreamSourceId};
use domain::upstream::UpstreamSourceKind;
use engine::upstream::{UpdateCheckErrorKind, UpstreamSourceStatus};
use gpui::{Context, Entity, Subscription};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum SourcesLoad {
    #[default]
    NotLoaded,
    Ready,
    Failed,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SourceCondition {
    Checking,
    UpdateAvailable,
    NewMembers {
        count: usize,
    },
    FolderMoved,
    /// The plugin's marketplace was read and does not have it any more.
    NotOffered,
    /// The source cannot be reached for another reason.
    Unavailable,
    Moved {
        to: String,
    },
    Offline {
        checked_at_ms: i64,
    },
    Paused,
    UpToDate,
    NotChecked,
}

pub(crate) const fn listed_in_settings(status: &UpstreamSourceStatus) -> bool {
    !matches!(
        status.source.kind,
        UpstreamSourceKind::KitlingCatalog { .. }
    )
}

pub(crate) fn follows_plugin(statuses: &[UpstreamSourceStatus], kind: &UpstreamSourceKind) -> bool {
    statuses.iter().any(|status| {
        status.source.kind.is_same_source(kind)
            && status
                .last_check
                .as_ref()
                .is_none_or(|check| check.moved_to().is_none())
    })
}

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
        Some(UpdateCheckErrorKind::FolderMissing)
            if matches!(status.source.kind, UpstreamSourceKind::Marketplace { .. }) =>
        {
            SourceCondition::NotOffered
        }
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

impl SourceCondition {
    /// Whether it stays until the person decides something in Settings › Sources. An update
    /// Kitling can bring in and a source it can't reach now are not decisions.
    const fn waits_for_a_decision(&self) -> bool {
        matches!(
            self,
            Self::NewMembers { .. } | Self::FolderMoved | Self::NotOffered | Self::Moved { .. }
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SourceActionFailure {
    StopUpdates,
    Remove,
    Pause,
    Resume,
    OpenMarketplace,
    ChangeFolder,
    Update,
    AddNewMembers,
    SkipNewMembers,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CheckRun(u64);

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

#[derive(Default)]
pub(crate) struct SourcesState {
    statuses: Arc<Vec<UpstreamSourceStatus>>,
    by_resource: HashMap<ResourceId, usize>,
    load: SourcesLoad,
    all_check: Option<CheckPhase>,
    source_checks: BTreeMap<UpstreamSourceId, CheckPhase>,
    /// The last check run issued; kept across resets, so a run from before one never matches.
    runs: u64,
    check_failed: bool,
    action_failed: Option<(UpstreamSourceId, SourceActionFailure)>,
    opening_marketplace: Option<UpstreamSourceId>,
    updating: Vec<UpstreamSourceId>,
    statuses_revision: u64,
    skills: HashMap<String, ResourceId>,
    skills_read: Option<Arc<Vec<engine::upstream::LibrarySkill>>>,
    eval_runs: Option<(Entity<desktop_app::eval_runs::EvalRuns>, Subscription)>,
}

impl SourcesState {
    pub(crate) fn statuses(&self) -> &[UpstreamSourceStatus] {
        &self.statuses
    }

    pub(crate) fn shared_statuses(&self) -> Arc<Vec<UpstreamSourceStatus>> {
        Arc::clone(&self.statuses)
    }

    /// How many sources Settings › Sources asks something about. One being checked again still
    /// counts, so the count doesn't blink.
    pub(crate) fn waiting(&self) -> usize {
        self.statuses
            .iter()
            .filter(|status| {
                listed_in_settings(status) && condition(status, false).waits_for_a_decision()
            })
            .count()
    }

    /// The plugin sources from the marketplace `key` names ([`marketplace_key`] of each
    /// plugin's catalog): what removing that marketplace removes.
    ///
    /// [`marketplace_key`]: engine::marketplace_follow::marketplace_key
    pub(crate) fn sources_of_marketplace(&self, key: &str) -> Vec<&UpstreamSourceStatus> {
        self.statuses
            .iter()
            .filter(|status| {
                matches!(
                    &status.source.kind,
                    domain::upstream::UpstreamSourceKind::Marketplace { catalog, .. }
                        if engine::marketplace_follow::marketplace_key(catalog) == key
                )
            })
            .collect()
    }

    pub(crate) fn follow_eval_runs(
        &mut self,
        runs: Entity<desktop_app::eval_runs::EvalRuns>,
        cx: &mut Context<Self>,
    ) {
        let observed = cx.observe(&runs, |_, _, cx| cx.notify());
        self.eval_runs = Some((runs, observed));
        cx.notify();
    }

    pub(crate) fn eval_runs(&self) -> Option<&Entity<desktop_app::eval_runs::EvalRuns>> {
        self.eval_runs.as_ref().map(|(runs, _)| runs)
    }

    pub(crate) const fn statuses_revision(&self) -> u64 {
        self.statuses_revision
    }

    pub(crate) fn action_failed_for(
        &self,
        source_id: &UpstreamSourceId,
    ) -> Option<SourceActionFailure> {
        self.action_failed
            .as_ref()
            .filter(|(failed, _)| failed == source_id)
            .map(|(_, action)| *action)
    }

    pub(crate) fn action_ended(
        &mut self,
        source_id: UpstreamSourceId,
        failed: Option<SourceActionFailure>,
        cx: &mut Context<Self>,
    ) {
        self.action_failed = failed.map(|action| (source_id, action));
        cx.notify();
    }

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

    pub(crate) fn update_ended(
        &mut self,
        source_id: UpstreamSourceId,
        failed: bool,
        cx: &mut Context<Self>,
    ) {
        self.updating.retain(|id| *id != source_id);
        self.action_ended(source_id, failed.then_some(SourceActionFailure::Update), cx);
    }

    pub(crate) fn new_members_ended(
        &mut self,
        source_id: UpstreamSourceId,
        failed: Option<SourceActionFailure>,
        cx: &mut Context<Self>,
    ) {
        self.updating.retain(|id| *id != source_id);
        self.action_ended(source_id, failed, cx);
    }

    pub(crate) fn is_updating(&self, source_id: &UpstreamSourceId) -> bool {
        self.updating.contains(source_id)
    }

    pub(crate) fn is_opening_marketplace(&self, source_id: &UpstreamSourceId) -> bool {
        self.opening_marketplace.as_ref() == Some(source_id)
    }

    pub(crate) const fn check_failed(&self) -> bool {
        self.check_failed
    }

    #[cfg(test)]
    pub(crate) const fn is_checking_all(&self) -> bool {
        self.all_check.is_some()
    }

    pub(crate) const fn shows_checking_all(&self) -> bool {
        matches!(self.all_check, Some(CheckPhase::Shown(_)))
    }

    pub(crate) const fn load(&self) -> SourcesLoad {
        self.load
    }

    pub(crate) fn is_checking(&self, source_id: &UpstreamSourceId) -> bool {
        self.all_check.is_some() || self.source_checks.contains_key(source_id)
    }

    pub(crate) fn shows_checking(&self, source_id: &UpstreamSourceId) -> bool {
        self.shows_checking_all()
            || matches!(
                self.source_checks.get(source_id),
                Some(CheckPhase::Shown(_))
            )
    }

    pub(crate) fn condition_of(&self, status: &UpstreamSourceStatus) -> SourceCondition {
        condition(status, self.shows_checking(&status.source.id))
    }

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

    pub(crate) fn for_resource(&self, resource_id: &ResourceId) -> Option<&UpstreamSourceStatus> {
        self.by_resource
            .get(resource_id)
            .and_then(|index| self.statuses.get(*index))
    }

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

    #[cfg(test)]
    pub(crate) fn with_statuses(statuses: Vec<UpstreamSourceStatus>) -> Self {
        let mut state = Self::default();
        state.set_statuses(Arc::new(statuses));
        state
    }

    #[cfg(test)]
    pub(crate) fn with_skills(skills: Vec<engine::upstream::LibrarySkill>) -> Self {
        let mut state = Self::default();
        state.set_skills(Arc::new(skills));
        state
    }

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

    pub(crate) fn plugin_line(&self, resource_id: &ResourceId) -> Option<String> {
        self.for_resource(resource_id)
            .filter(|status| matches!(status.source.kind, UpstreamSourceKind::Marketplace { .. }))
            .map(|status| super::source_presenters::source_name(&status.source.kind))
    }

    /// A Resource's row line about its source: "From plugin grepika" for a plugin member, then
    /// "Updates paused" or "Update available" when its updates wait, in words rather than a
    /// mark, or `update_check` instead when its update waits on its eval check ("Update waits:
    /// check paused"). `None` for a Resource that follows no source, or a git member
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
            (Some(plugin), Some(marker)) => Some(format!("{plugin}. {marker}")),
            (plugin, marker) => plugin.or(marker),
        }
    }

    pub(crate) fn has_pick(&self, id: &domain::upstream::UpstreamName) -> bool {
        self.statuses.iter().any(|status| {
            matches!(&status.source.kind, UpstreamSourceKind::KitlingCatalog { entry } if entry == id)
        })
    }

    pub(crate) fn has_plugin(&self, kind: &UpstreamSourceKind) -> bool {
        follows_plugin(&self.statuses, kind)
    }

    pub(crate) fn library_skill(&self, name: &str) -> Option<&ResourceId> {
        if !domain::identifiers::ResourceSlug::follows_name(name) {
            return None;
        }
        self.skills.get(domain::resource::slugify(name).as_str())
    }

    pub(crate) fn show_skills(
        &mut self,
        skills: Arc<Vec<engine::upstream::LibrarySkill>>,
        cx: &mut Context<Self>,
    ) {
        if self.set_skills(skills) {
            cx.notify();
        }
    }

    pub(crate) fn status(&self, source_id: &UpstreamSourceId) -> Option<&UpstreamSourceStatus> {
        self.statuses
            .iter()
            .find(|status| &status.source.id == source_id)
    }

    pub(crate) fn show(
        &mut self,
        observed: Observed<Arc<Vec<UpstreamSourceStatus>>>,
        cx: &mut Context<Self>,
    ) {
        let (replaced, load) = match observed {
            Observed::Ready(statuses) => {
                let replaced = self.set_statuses(statuses);
                if replaced {
                    desktop_app::diagnostics::event(
                        desktop_app::diagnostics::Milestone::SourcesCurrent,
                    );
                }
                (replaced, SourcesLoad::Ready)
            }
            Observed::Waiting(Some(statuses)) | Observed::NeedsRead(Some(statuses)) => {
                (self.set_statuses(statuses), SourcesLoad::Ready)
            }
            Observed::Waiting(None) | Observed::NeedsRead(None) => (false, self.load),
            Observed::Busy { retained, error } | Observed::Failed { retained, error } => {
                tracing::warn!(%error, "could not read the sources");
                let replaced = retained.is_some_and(|statuses| self.set_statuses(statuses));
                (replaced, SourcesLoad::Failed)
            }
        };
        if replaced || load != self.load {
            self.load = load;
            cx.notify();
        }
    }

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

    fn check_phase(&mut self, source_id: Option<&UpstreamSourceId>) -> Option<&mut CheckPhase> {
        match source_id {
            None => self.all_check.as_mut(),
            Some(source_id) => self.source_checks.get_mut(source_id),
        }
    }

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
            same_named: Vec::new(),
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

    #[test]
    fn sources_wait_only_while_they_ask_for_a_decision() {
        let mut new_skills = check(Some(pin('a')), None);
        new_skills.changed_members.clear();
        new_skills.new_members = vec![UpstreamPath::parse("skills/ship-it").ok()];
        let gone = |kind| check(None, Some(kind));
        for (check, waiting) in [
            (Some(new_skills.clone()), 1),
            (Some(gone(UpdateCheckErrorKind::FolderMissing)), 1),
            (Some(gone(UpdateCheckErrorKind::Moved)), 1),
            (Some(gone(UpdateCheckErrorKind::Offline)), 0),
            (Some(gone(UpdateCheckErrorKind::Unavailable)), 0),
            (Some(check(Some(pin('b')), None)), 0),
            (Some(check(None, None)), 0),
            (None, 0),
        ] {
            let sources = SourcesState::with_statuses(vec![status(check.clone())]);
            assert_eq!(sources.waiting(), waiting, "{check:?}");
        }
        let two = SourcesState::with_statuses(vec![
            status(Some(new_skills)),
            status(Some(gone(UpdateCheckErrorKind::FolderMissing))),
            status(None),
        ]);
        assert_eq!(two.waiting(), 2, "sources, not skills");
    }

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
            assert!(
                !sources.reveal_check(run, None, cx),
                "the first check's late timer does not reveal the second"
            );
            assert!(!sources.shows_checking_all());
            sources.finish_check(run, None, Err("late".into()), cx);
            assert!(
                sources.is_checking(&source_id),
                "an old answer ended the new check"
            );
            sources.finish_check(again, None, Ok(()), cx);
            let one = sources
                .begin_check(Some(&source_id), cx)
                .unwrap_or_else(|| panic!("the check did not start"));
            sources.finish_check(one, Some(&source_id), Ok(()), cx);
            assert!(
                !sources.reveal_check(one, Some(&source_id), cx),
                "a reveal after the check finished does nothing"
            );
            assert!(!sources.shows_checking(&source_id));
        });
    }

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

    #[gpui::test]
    fn a_check_answering_after_a_switch_is_dropped(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;
        let sources = cx.new(|_| SourcesState::default());
        sources.update(cx, |sources, cx| {
            let old_run = sources
                .begin_check(None, cx)
                .unwrap_or_else(|| panic!("the check did not start"));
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
            Some("From plugin grepika. Updates paused")
        );
        plugin.members[0].updates = FollowState::Following;
        assert_eq!(line(&plugin).as_deref(), Some("From plugin grepika"));
    }
}
