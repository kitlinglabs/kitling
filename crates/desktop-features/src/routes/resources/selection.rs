//! The Resources route's selection: which Resource is selected, whether its details are shown,
//! and whether the inspector is loading or showing it. While several are selected
//! ([`ManySelection`], docs/library-clarity-plan.md Phase 5) no single Resource is: the details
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

/// A selected Resource as its row last showed it: what a Delete acts on, whether it is off,
/// which decides whether the selection bar turns it off or on, and its tags, which the Tag
/// popover ticks.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SelectedResource {
    pub(crate) target: DeletionTarget,
    pub(crate) off: bool,
    pub(crate) tags: Vec<String>,
}

impl SelectedResource {
    /// A listed row as the selection remembers it; none for a row the list read did not produce.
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
    /// The selected Resources, in the order they were selected; a set, so a whole page selects
    /// and is checked in linear time.
    ids: IndexSet<ResourceId>,
    /// Where Shift extends from: the last row toggled.
    anchor: Option<ResourceId>,
    /// The row the keyboard is on.
    cursor: Option<ResourceId>,
    /// The selection before the current Shift range, which a new range replaces.
    base: IndexSet<ResourceId>,
}

impl ManySelection {
    /// `ids` selected, extending from `anchor`.
    pub(crate) fn new(ids: Vec<ResourceId>, anchor: Option<ResourceId>) -> Self {
        let ids: IndexSet<ResourceId> = ids.into_iter().collect();
        Self {
            base: ids.clone(),
            ids,
            cursor: anchor.clone(),
            anchor,
        }
    }

    /// The selected Resources, in the order they were selected.
    pub(crate) fn ids(&self) -> impl ExactSizeIterator<Item = &ResourceId> {
        self.ids.iter()
    }

    /// How many Resources are selected.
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

    /// Space, or a click while selecting: `id` in or out; it becomes the anchor.
    pub(crate) fn toggle(&mut self, id: &ResourceId) {
        if !self.ids.shift_remove(id) {
            self.ids.insert(id.clone());
        }
        self.anchor = Some(id.clone());
        self.cursor = Some(id.clone());
        self.base.clone_from(&self.ids);
    }

    /// Shift-click or Shift+↑/↓: every shown row from the anchor to `target` joins what was
    /// selected before this range. An anchor no longer shown starts over at `target`.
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

    /// ⌘A: every shown row joins the selection.
    pub(crate) fn select_all(&mut self, shown: &[ResourceId]) {
        self.ids.extend(shown.iter().cloned());
        self.base.clone_from(&self.ids);
        if self.cursor.is_none() {
            self.cursor = shown.first().cloned();
        }
    }

    /// Whether every shown row is selected.
    pub(crate) fn all_selected<'a>(&self, shown: impl IntoIterator<Item = &'a ResourceId>) -> bool {
        shown.into_iter().all(|id| self.ids.contains(id))
    }

    /// ↑/↓ while selecting: the keyboard moves to `id`, the selection stays.
    pub(crate) fn move_to(&mut self, id: ResourceId) {
        self.cursor = Some(id);
    }

    /// The keyboard's row becomes the anchor, for a Shift range with none set.
    pub(crate) fn set_anchor_at_cursor(&mut self) {
        self.anchor.clone_from(&self.cursor);
        self.base.clone_from(&self.ids);
    }
}

#[derive(Default)]
pub(crate) struct Selection {
    selected_id: Option<ResourceId>,
    inspector_visible: bool,
    /// The inspector is loading or already shows the selected Resource.
    inspector_pending: bool,
    /// Several Resources are selected; no single one is.
    many: Option<ManySelection>,
    /// What a Delete acts on, and whether it is off, for each Resource selected while
    /// selecting, as its row last showed it: a row a filter hides keeps its target.
    targets: HashMap<ResourceId, SelectedResource>,
    /// The kinds of `targets` and whether each is off, in selection order (see
    /// [`Self::many_members`]); worked out when the selection or its rows change.
    members: Vec<(ResourceKind, bool)>,
    /// How many of `targets` carry each tag (see [`Self::many_tag_counts`]).
    tag_counts: BTreeMap<String, usize>,
}

impl Selection {
    /// The single selected Resource; none while several are selected.
    pub(crate) const fn selected_id(&self) -> Option<&ResourceId> {
        if self.many.is_some() {
            return None;
        }
        self.selected_id.as_ref()
    }

    /// Whether `id` is the selected Resource.
    pub(crate) fn is_selected(&self, id: &str) -> bool {
        self.selected_id()
            .is_some_and(|selected| selected.as_str() == id)
    }

    /// The selection of several, while selecting.
    pub(crate) const fn many(&self) -> Option<&ManySelection> {
        self.many.as_ref()
    }

    /// Starts selecting several with `many`, remembering the shown rows.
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

    /// Changes the selection of several, then remembers the shown rows.
    pub(crate) fn update_many(
        &mut self,
        shown: impl IntoIterator<Item = SelectedResource>,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut ManySelection),
    ) {
        let Some(many) = self.many.as_mut() else {
            return;
        };
        change(many);
        self.remember(shown);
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

    /// The selected Resources with a Delete target, in the order they were selected.
    pub(crate) fn many_resources(&self) -> Vec<SelectedResource> {
        self.many.as_ref().map_or_else(Vec::new, |many| {
            many.ids()
                .filter_map(|id| self.targets.get(id).cloned())
                .collect()
        })
    }

    /// The selected Resources' Delete targets, in the order they were selected.
    pub(crate) fn many_targets(&self) -> Vec<DeletionTarget> {
        self.many_resources()
            .into_iter()
            .map(|selected| selected.target)
            .collect()
    }

    /// The kinds of the selected Resources with a Delete target and whether each is off, in
    /// selection order, with a Turn off or Turn on in flight shown as it will leave them, as
    /// their rows show it. Borrowed when nothing selected is being switched.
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

    /// How many of the selected Resources carry each tag, by tag; worked out with the
    /// selection's members.
    pub(crate) const fn many_tag_counts(&self) -> &BTreeMap<String, usize> {
        &self.tag_counts
    }

    /// Ends selecting several; returns the anchor, which the details reopen on.
    pub(crate) fn end_many(&mut self, cx: &mut Context<Self>) -> Option<ResourceId> {
        let many = self.many.take()?;
        self.targets.clear();
        self.members.clear();
        self.tag_counts.clear();
        cx.notify();
        many.anchor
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
