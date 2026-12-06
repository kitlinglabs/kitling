//! The Delete sheet's state (docs/library-clarity-plan.md, Phase 2): the Resources it deletes,
//! each with its deletion plan as it answers, and what the sheet shows around them.

use super::ResourceDeletionContext;
use crate::routes::resources::delete_sheet_presenters::{
    MemberReview, SheetAction, SheetBody, SheetMember, delete_title, sheet_action, sheet_body,
};
use domain::library::Project;
use engine::insights::deletion::ResourceDeletionPlan;

/// A plan older than this is read again when Delete is pressed, a minute before the Library
/// would refuse it (`DEFAULT_DELETION_PLAN_MAX_AGE_MS`).
pub(crate) const PLAN_REFRESH_AFTER_MS: i64 = 4 * 60 * 1_000;

/// Whether a plan made at `created_at_ms` is too old to delete with at `now_ms`.
pub(crate) const fn plan_is_stale(created_at_ms: i64, now_ms: i64) -> bool {
    now_ms.saturating_sub(created_at_ms) > PLAN_REFRESH_AFTER_MS
}

/// Now, in UTC epoch milliseconds, as plans are stamped.
pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| i64::try_from(elapsed.as_millis()).ok())
        .unwrap_or(i64::MAX)
}

/// Whether two plans for one Resource review the same thing: its version and every copy.
pub(crate) fn same_review(left: &ResourceDeletionPlan, right: &ResourceDeletionPlan) -> bool {
    left.precondition == right.precondition
        && left.artifacts == right.artifacts
        && left.linked_aliases == right.linked_aliases
}

/// What a Delete is waiting for after the first read.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Recheck {
    /// Nothing: the sheet shows what it read.
    #[default]
    Idle,
    /// Check again (or Try again): read every plan again and show them.
    Check,
    /// Delete found a plan too old: read again, and delete if nothing changed.
    BeforeDelete,
}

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
    /// Bumped by every read, so a reply to an older one is dropped.
    generation: u64,
    /// Plans answered in the current re-read, in member order.
    rechecked: Vec<Option<MemberReview>>,
}

impl DeleteSheet {
    /// Opens on `members`, every plan on its way. Paths shorten against `home`.
    pub(super) fn open(
        &mut self,
        members: Vec<(SheetMember, ResourceDeletionContext)>,
        unreported: Option<String>,
        projects: Vec<Project>,
        home: Option<String>,
    ) -> u64 {
        let (members, contexts) = members.into_iter().unzip();
        *self = Self {
            members,
            contexts,
            unreported,
            projects,
            home,
            open: true,
            generation: self.generation + 1,
            ..Self::default()
        };
        self.generation
    }

    pub(crate) const fn close(&mut self) {
        self.open = false;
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

    /// The action beside Cancel; busy while a re-read runs.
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

    /// The first read of member `index` answered.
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

    /// Member `index` of read `generation` was asked about a version the Library no longer
    /// holds: it is asked again at `current`, and the sheet says it changed. False when the read
    /// is over or `current` is the version already asked about.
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

    /// Starts reading every plan again for `recheck`; returns its generation.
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

    /// One plan of a re-read answered. Once every plan has, returns what the re-read was for,
    /// with whether any plan differs from the one shown, and shows the new plans.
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

    /// Whether any plan shown is too old to delete with at `now_ms`.
    pub(crate) fn stale(&self, now_ms: i64) -> bool {
        self.members.iter().any(|member| {
            matches!(&member.review, MemberReview::Planned(plan) if plan_is_stale(plan.created_at_ms, now_ms))
        })
    }

    /// Changes every plan shown, as if it had been read so.
    #[cfg(test)]
    pub(crate) fn edit_shown_plans(&mut self, edit: impl Fn(&mut ResourceDeletionPlan)) {
        for member in &mut self.members {
            if let MemberReview::Planned(plan) = &mut member.review {
                edit(plan);
            }
        }
    }
}
