//! The Delete sheet's state: the Resources it deletes,
//! each with its deletion plan as it answers, and what the sheet shows around them.

use super::ResourceDeletionContext;
use crate::routes::resources::delete_sheet_presenters::{
    MemberReview, SheetAction, SheetBody, SheetMember, UninstallOffer, delete_title, sheet_action,
    sheet_body, uninstall_offers,
};
use domain::library::Project;
use engine::insights::deletion::ResourceDeletionPlan;

pub(crate) const PLAN_REFRESH_AFTER_MS: i64 = 4 * 60 * 1_000;

pub(crate) const fn plan_is_stale(created_at_ms: i64, now_ms: i64) -> bool {
    now_ms.saturating_sub(created_at_ms) > PLAN_REFRESH_AFTER_MS
}

pub(crate) fn now_ms() -> i64 {
    runtime::now_ms()
}

pub(crate) fn same_review(left: &ResourceDeletionPlan, right: &ResourceDeletionPlan) -> bool {
    left.precondition == right.precondition
        && left.artifacts == right.artifacts
        && left.linked_aliases == right.linked_aliases
        && left.links == right.links
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Recheck {
    #[default]
    Idle,
    Check,
    BeforeDelete,
}

/// Runs once the person confirms the sheet, and never when they cancel it.
pub(crate) type OnConfirmed = Box<dyn FnOnce(&mut gpui::App)>;

#[derive(Default)]
pub(crate) struct DeleteSheet {
    members: Vec<SheetMember>,
    contexts: Vec<ResourceDeletionContext>,
    unreported: Option<String>,
    projects: Vec<Project>,
    home: Option<String>,
    open: bool,
    folders_open: bool,
    changed: bool,
    recheck: Recheck,
    generation: u64,
    rechecked: Vec<Option<MemberReview>>,
    /// The offered plugins the person ticked to uninstall too, by harness and plugin id.
    uninstall_chosen: Vec<(domain::harness::HarnessId, String)>,
    on_confirmed: Option<OnConfirmed>,
}

impl DeleteSheet {
    pub(super) fn open(
        &mut self,
        members: Vec<(SheetMember, ResourceDeletionContext)>,
        unreported: Option<String>,
        on_confirmed: Option<OnConfirmed>,
        projects: Vec<Project>,
        home: Option<String>,
    ) -> u64 {
        let (members, contexts) = members.into_iter().unzip();
        *self = Self {
            members,
            contexts,
            unreported,
            on_confirmed,
            projects,
            home,
            open: true,
            generation: self.generation + 1,
            ..Self::default()
        };
        self.generation
    }

    pub(super) const fn take_on_confirmed(&mut self) -> Option<OnConfirmed> {
        self.on_confirmed.take()
    }

    pub(crate) fn close(&mut self) {
        self.open = false;
        self.on_confirmed = None;
        self.recheck = Recheck::Idle;
        self.generation += 1;
    }

    pub(crate) const fn generation(&self) -> u64 {
        self.generation
    }

    pub(crate) const fn is_open(&self) -> bool {
        self.open
    }

    pub(crate) fn members(&self) -> &[SheetMember] {
        &self.members
    }

    pub(super) fn contexts(&self) -> &[ResourceDeletionContext] {
        &self.contexts
    }

    pub(crate) fn title(&self) -> String {
        delete_title(&self.members)
    }

    pub(crate) fn body(&self) -> SheetBody {
        sheet_body(&self.members, &self.projects, self.home.as_deref())
    }

    pub(crate) fn action(&self) -> SheetAction {
        sheet_action(&self.members)
    }

    pub(crate) fn unreported(&self) -> Option<&str> {
        self.unreported.as_deref()
    }

    pub(crate) const fn busy(&self) -> bool {
        !matches!(self.recheck, Recheck::Idle)
    }

    pub(crate) const fn changed(&self) -> bool {
        self.changed
    }

    pub(crate) const fn folders_open(&self) -> bool {
        self.folders_open
    }

    pub(crate) const fn toggle_folders(&mut self) {
        self.folders_open = !self.folders_open;
    }

    pub(super) fn accept(&mut self, generation: u64, index: usize, review: MemberReview) -> bool {
        if generation != self.generation || !self.open {
            return false;
        }
        let Some(member) = self.members.get_mut(index) else {
            return false;
        };
        member.review = review;
        true
    }

    /// Whether every member has its first answer: a plan, or why it can't be checked.
    pub(super) fn ready(&self) -> bool {
        self.members
            .iter()
            .all(|member| member.review != MemberReview::Loading)
    }

    pub(super) fn follow_change(
        &mut self,
        generation: u64,
        index: usize,
        current: domain::lineage::Precondition,
    ) -> bool {
        if generation != self.generation || !self.open {
            return false;
        }
        let Some(context) = self.contexts.get_mut(index) else {
            return false;
        };
        if context.precondition == current {
            return false;
        }
        context.precondition = current;
        self.changed = true;
        true
    }

    pub(super) fn begin_recheck(&mut self, recheck: Recheck) -> u64 {
        self.generation += 1;
        self.recheck = recheck;
        self.rechecked = vec![None; self.members.len()];
        if recheck == Recheck::Check {
            self.changed = false;
            for member in &mut self.members {
                member.review = MemberReview::Loading;
            }
        }
        self.generation
    }

    pub(super) fn accept_recheck(
        &mut self,
        generation: u64,
        index: usize,
        review: MemberReview,
    ) -> Option<(Recheck, bool)> {
        if generation != self.generation || !self.open {
            return None;
        }
        *self.rechecked.get_mut(index)? = Some(review);
        if self.rechecked.iter().any(Option::is_none) {
            return None;
        }
        let recheck = std::mem::take(&mut self.recheck);
        let mut differs = false;
        for (member, review) in self.members.iter_mut().zip(self.rechecked.drain(..)) {
            let review = review.unwrap_or(MemberReview::Loading);
            differs |= match (&member.review, &review) {
                (MemberReview::Planned(shown), MemberReview::Planned(read)) => {
                    !same_review(shown, read)
                }
                (shown, read) => shown != read,
            };
            member.review = review;
        }
        if recheck == Recheck::BeforeDelete {
            self.changed = differs;
        }
        Some((recheck, differs))
    }

    pub(crate) fn stale(&self, now_ms: i64) -> bool {
        self.members.iter().any(|member| {
            matches!(&member.review, MemberReview::Planned(plan) if plan_is_stale(plan.created_at_ms, now_ms))
        })
    }

    #[cfg(test)]
    pub(crate) fn edit_shown_plans(&mut self, edit: impl Fn(&mut ResourceDeletionPlan)) {
        for member in &mut self.members {
            if let MemberReview::Planned(plan) = &mut member.review {
                edit(plan);
            }
        }
    }

    /// The plugins the sheet offers to uninstall, each with whether it is ticked.
    pub(crate) fn uninstall_offers(&self) -> Vec<(UninstallOffer, bool)> {
        uninstall_offers(&self.members)
            .into_iter()
            .map(|offer| {
                let chosen = self.is_chosen(&offer);
                (offer, chosen)
            })
            .collect()
    }

    /// The ticked offers that are still offered: a member whose plan changed may have taken
    /// its plugin with it.
    pub(crate) fn chosen_uninstalls(&self) -> Vec<UninstallOffer> {
        uninstall_offers(&self.members)
            .into_iter()
            .filter(|offer| self.is_chosen(offer))
            .collect()
    }

    pub(crate) fn toggle_uninstall(&mut self, offer: &UninstallOffer) {
        let key = (offer.harness, offer.plugin_id.clone());
        if let Some(index) = self
            .uninstall_chosen
            .iter()
            .position(|chosen| *chosen == key)
        {
            self.uninstall_chosen.remove(index);
        } else {
            self.uninstall_chosen.push(key);
        }
    }

    fn is_chosen(&self, offer: &UninstallOffer) -> bool {
        self.uninstall_chosen
            .iter()
            .any(|(harness, id)| *harness == offer.harness && *id == offer.plugin_id)
    }
}
