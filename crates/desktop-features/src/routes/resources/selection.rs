//! The Resources route's selection: which Resource is selected, whether its details are shown,
//! and whether the inspector is loading or showing it. While several are selected
//! ([`ManySelection`], architecture docs Phase 5) no single Resource is: the details
//! close, and reopen on the anchor when selecting ends. The route writes these facts here as they
//! change; nothing else holds them. The collection, the detail pane, and the route layout observe
//! this small entity instead of the whole route, so an inspector edit does not re-lay out the
//! route.

use crate::routes::resources::resource_route::delete::DeletionTarget;
use domain::identifiers::ResourceId;
use domain::resource::ResourceKind;
use gpui::Context;
use indexmap::IndexSet;
use std::collections::{BTreeMap, HashMap};

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SelectedResource {
    pub(crate) target: DeletionTarget,
    pub(crate) off: bool,
    pub(crate) tags: Vec<String>,
}

impl SelectedResource {
    pub(crate) fn from_entry(entry: &engine::read_models::ResourceListEntry) -> Option<Self> {
        Some(Self {
            target: DeletionTarget::from_entry(entry)?,
            off: entry.off,
            tags: entry.tags.clone(),
        })
    }
}

/// Several selected Resources. Positions come from the rows shown when a step is taken, never
/// from the selection itself, so the anchor stays on its Resource when a filter moves or hides
/// its row.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct ManySelection {
    ids: IndexSet<ResourceId>,
    anchor: Option<ResourceId>,
    cursor: Option<ResourceId>,
    base: IndexSet<ResourceId>,
}

impl ManySelection {
    pub(crate) fn new(ids: Vec<ResourceId>, anchor: Option<ResourceId>) -> Self {
        let ids: IndexSet<ResourceId> = ids.into_iter().collect();
        Self {
            base: ids.clone(),
            ids,
            cursor: anchor.clone(),
            anchor,
        }
    }

    pub(crate) fn ids(&self) -> impl ExactSizeIterator<Item = &ResourceId> {
        self.ids.iter()
    }

    pub(crate) fn len(&self) -> usize {
        self.ids.len()
    }

    pub(crate) const fn anchor(&self) -> Option<&ResourceId> {
        self.anchor.as_ref()
    }

    pub(crate) const fn cursor(&self) -> Option<&ResourceId> {
        self.cursor.as_ref()
    }

    pub(crate) fn contains(&self, id: &str) -> bool {
        self.ids.contains(id)
    }

    pub(crate) fn toggle(&mut self, id: &ResourceId) {
        if !self.ids.shift_remove(id) {
            self.ids.insert(id.clone());
        }
        self.anchor = Some(id.clone());
        self.cursor = Some(id.clone());
        self.base.clone_from(&self.ids);
    }

    pub(crate) fn extend_to(&mut self, target: &ResourceId, shown: &[ResourceId]) {
        let Some(to) = shown.iter().position(|id| id == target) else {
            return;
        };
        let from = self
            .anchor
            .as_ref()
            .and_then(|anchor| shown.iter().position(|id| id == anchor));
        let Some(from) = from else {
            self.anchor = Some(target.clone());
            self.cursor = Some(target.clone());
            self.ids.insert(target.clone());
            self.base.clone_from(&self.ids);
            return;
        };
        self.ids.clone_from(&self.base);
        self.ids
            .extend(shown[from.min(to)..=from.max(to)].iter().cloned());
        self.cursor = Some(target.clone());
    }

    pub(crate) fn select_all(&mut self, shown: &[ResourceId]) {
        self.ids.extend(shown.iter().cloned());
        self.base.clone_from(&self.ids);
        if self.cursor.is_none() {
            self.cursor = shown.first().cloned();
        }
    }

    pub(crate) fn all_selected<'a>(&self, shown: impl IntoIterator<Item = &'a ResourceId>) -> bool {
        shown.into_iter().all(|id| self.ids.contains(id))
    }

    pub(crate) fn move_to(&mut self, id: ResourceId) {
        self.cursor = Some(id);
    }

    pub(crate) fn set_anchor_at_cursor(&mut self) {
        self.anchor.clone_from(&self.cursor);
        self.base.clone_from(&self.ids);
    }

    /// Removes any selected id for which `keep` returns `false`, updating anchor, cursor, and
    /// base. Returns whether any selected ids remain.
    pub(crate) fn retain(&mut self, mut keep: impl FnMut(&ResourceId) -> bool) -> bool {
        self.ids.retain(|id| keep(id));
        self.base.retain(|id| self.ids.contains(id));
        if self
            .anchor
            .as_ref()
            .is_some_and(|id| !self.ids.contains(id))
        {
            self.anchor = self.ids.last().cloned();
        }
        if self
            .cursor
            .as_ref()
            .is_some_and(|id| !self.ids.contains(id))
        {
            self.cursor = self.ids.last().cloned();
        }
        !self.ids.is_empty()
    }
}

#[derive(Default)]
pub(crate) struct Selection {
    selected_id: Option<ResourceId>,
    inspector_visible: bool,
    inspector_pending: bool,
    many: Option<ManySelection>,
    targets: HashMap<ResourceId, SelectedResource>,
    members: Vec<(ResourceKind, bool)>,
    tag_counts: BTreeMap<String, usize>,
}

impl Selection {
    pub(crate) const fn selected_id(&self) -> Option<&ResourceId> {
        if self.many.is_some() {
            return None;
        }
        self.selected_id.as_ref()
    }

    pub(crate) fn is_selected(&self, id: &str) -> bool {
        self.selected_id()
            .is_some_and(|selected| selected.as_str() == id)
    }

    pub(crate) const fn many(&self) -> Option<&ManySelection> {
        self.many.as_ref()
    }

    pub(crate) fn begin_many(
        &mut self,
        many: ManySelection,
        shown: impl IntoIterator<Item = SelectedResource>,
        cx: &mut Context<Self>,
    ) {
        self.many = Some(many);
        self.targets.clear();
        self.remember(shown);
        cx.notify();
    }

    /// Applies `change`, then remembers the shown rows `shown` returns for the predicate it is
    /// given: Resources newly selected that the selection does not know yet.
    pub(crate) fn update_many(
        &mut self,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut ManySelection),
        shown: impl FnOnce(&dyn Fn(&ResourceId) -> bool) -> Vec<SelectedResource>,
    ) {
        let Some(many) = self.many.as_mut() else {
            return;
        };
        change(many);
        let (many, targets) = (&*many, &self.targets);
        let added = shown(&|id| many.contains(id.as_str()) && !targets.contains_key(id));
        self.remember(added);
        cx.notify();
    }

    /// Remembers the rows of a page read again while selecting (a Turn off changed them, say);
    /// notifies only when what the selection bar shows changed.
    pub(crate) fn remember_shown(
        &mut self,
        shown: impl IntoIterator<Item = SelectedResource>,
        cx: &mut Context<Self>,
    ) {
        if self.many.is_none() {
            return;
        }
        let before = (
            std::mem::take(&mut self.members),
            std::mem::take(&mut self.tag_counts),
        );
        self.remember(shown);
        if (&self.members, &self.tag_counts) != (&before.0, &before.1) {
            cx.notify();
        }
    }

    fn remember(&mut self, shown: impl IntoIterator<Item = SelectedResource>) {
        let Some(many) = &self.many else {
            return;
        };
        for selected in shown {
            if many.contains(selected.target.resource_id.as_str()) {
                self.targets
                    .insert(selected.target.resource_id.clone(), selected);
            }
        }
        self.targets.retain(|id, _| many.contains(id.as_str()));
        self.members = many
            .ids()
            .filter_map(|id| {
                self.targets
                    .get(id)
                    .map(|selected| (selected.target.kind, selected.off))
            })
            .collect();
        self.tag_counts = BTreeMap::new();
        for selected in many.ids().filter_map(|id| self.targets.get(id)) {
            for tag in &selected.tags {
                *self.tag_counts.entry(tag.clone()).or_default() += 1;
            }
        }
    }

    pub(crate) fn many_resources(&self) -> Vec<SelectedResource> {
        self.many.as_ref().map_or_else(Vec::new, |many| {
            many.ids()
                .filter_map(|id| self.targets.get(id).cloned())
                .collect()
        })
    }

    pub(crate) fn many_targets(&self) -> Vec<DeletionTarget> {
        self.many_resources()
            .into_iter()
            .map(|selected| selected.target)
            .collect()
    }

    pub(crate) fn many_members(
        &self,
        pending: &desktop_app::pending_changes::PendingResources,
    ) -> std::borrow::Cow<'_, [(ResourceKind, bool)]> {
        use desktop_app::pending_changes::Expected;
        let Some(many) = self.many.as_ref().filter(|_| !pending.is_empty()) else {
            return std::borrow::Cow::Borrowed(&self.members);
        };
        let shown_off = |selected: &SelectedResource| match pending
            .expected(&selected.target.resource_id, None)
        {
            Some(Expected::Off(off)) => off,
            Some(Expected::Deleted | Expected::Kept(_) | Expected::Written) | None => selected.off,
        };
        let selected = || many.ids().filter_map(|id| self.targets.get(id));
        if selected().all(|selected| shown_off(selected) == selected.off) {
            return std::borrow::Cow::Borrowed(&self.members);
        }
        std::borrow::Cow::Owned(
            selected()
                .map(|selected| (selected.target.kind, shown_off(selected)))
                .collect(),
        )
    }

    pub(crate) const fn many_tag_counts(&self) -> &BTreeMap<String, usize> {
        &self.tag_counts
    }

    pub(crate) fn end_many(&mut self, cx: &mut Context<Self>) -> Option<ResourceId> {
        let many = self.many.take()?;
        self.targets.clear();
        self.members.clear();
        self.tag_counts.clear();
        cx.notify();
        many.anchor
    }

    /// Prunes `removed` from the active multi-selection, leaving selecting when none remain.
    pub(crate) fn remove_many(&mut self, removed: &[ResourceId], cx: &mut Context<Self>) {
        if removed.is_empty() {
            return;
        }
        let Some(many) = self.many.as_mut() else {
            return;
        };
        let before = many.len();
        if !many.retain(|id| !removed.contains(id)) {
            self.end_many(cx);
            return;
        }
        if many.len() != before {
            self.remember(std::iter::empty());
            cx.notify();
        }
    }

    pub(crate) const fn inspector_visible(&self) -> bool {
        self.inspector_visible
    }

    pub(crate) const fn inspector_pending(&self) -> bool {
        self.inspector_pending
    }

    pub(crate) fn set_selected_id(
        &mut self,
        selected_id: Option<ResourceId>,
        cx: &mut Context<Self>,
    ) {
        if self.selected_id != selected_id {
            self.selected_id = selected_id;
            cx.notify();
        }
    }

    pub(crate) fn set_inspector_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.inspector_visible != visible {
            self.inspector_visible = visible;
            cx.notify();
        }
    }

    pub(crate) fn set_inspector_pending(&mut self, pending: bool, cx: &mut Context<Self>) {
        if self.inspector_pending != pending {
            self.inspector_pending = pending;
            cx.notify();
        }
    }
}

#[cfg(test)]
#[path = "selection_tests.rs"]
mod tests;
