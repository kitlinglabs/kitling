// Modified for gpui-pre (snapshot of zed@a36d485): use AccessKit 0.25's TreeInfo type.
//! Accessibility support, provided by [AccessKit][accesskit].
//!
//! There are user-facing guide-level docs [here](crate::_accessibility).
//!
//! ## Architecture
//!
//! ```text
//!                              ┌────────────────────────────────┐   ┌─────────────────────┐
//!                           ┌─▶│ AccessKit Adapter (MacOS)      │◀─▶│ MacOS System APIs   │
//!                           │  └────────────────────────────────┘   └─────────────────────┘
//!                           │
//! ┌──────┐   ┌───────────┐  │  ┌────────────────────────────────┐   ┌─────────────────────┐
//! │ GPUI │◀─▶│ AccessKit │◀─┼─▶│ AccessKit Adapter (Windows)    │◀─▶│ Windows System APIs │
//! └──────┘   └───────────┘  │  └────────────────────────────────┘   └─────────────────────┘
//!                           │
//!                           │  ┌────────────────────────────────┐   ┌─────────────────────┐
//!                           └─▶│ AccessKit Adapter (Linux)      │◀─▶│ dbus                │
//!                              └────────────────────────────────┘   └─────────────────────┘
//! ```
//!
//! In order for GPUI apps to be usable for people using assistive technology,
//! we must do a few things:
//! - Inform the system when the UI changes meaningfully. This includes:
//!   - Reporting new/removed/changed UI elements
//!   - *Not* reporting irrelevant UI changes, e.g. an invisible `div()` being
//!     added.
//!   - Reporting the appearance and capabilities of each UI element. For example:
//!     - What does this piece of text say?
//!     - How far along is this progress bar?
//!     - Can this node be focused?
//!     - Can this node have a value directly assigned? (e.g. a slider)
//! - Allowing the system to interact with the UI by dispatching actions to
//!   nodes. Note that AccessKit has its own [`Action`] type, which is not the
//!   [`crate::Action`] trait.
//! - Activate and deactivate accessibility features when requested by the
//!   system.
//!
//! Activating and deactivating at the right time is trivial, so I won't go into
//! detail here. The other two are almost orthogonal in implementation.
//!
//! The state for both lives in the [`A11y`] struct in this module.
//!
//! ### Reporting UI changes
//!
//! Every frame, we build a [`TreeUpdate`] and send it to the platform-specific
//! adapter. A [`TreeUpdate`] is a representation of a subset of the UI tree.
//! When the adapter receives the update, it diffs it against the previous
//! update, and calls platform-specific APIs to inform screen readers about the
//! changes. Nodes may have been created, destroyed, or updated.
//!
//! Each node has an ID, and this ID *should* be stable across frames. If a
//! node's ID changes, then, from AccessKit's point of view, it is a different
//! node.
//!
//! We derive the node ID from the [`GlobalElementId`] in
//! [`GlobalElementId::accesskit_node_id`]. Nodes without [`GlobalElementId`]s
//! cannot produce an AccessKit [`NodeId`], and so are not included in the
//! accessibility tree. We try to warn when using accessibility APIs on
//! [`div()`] without setting an ID.
//!
//! This all happens in [`Drawable::prepaint`]. The [`A11y`] struct maintains a
//! stack of nodes during prepainting, which we can use to calculate the
//! [`NodeId`]s, and record parent-child relationships. Once all [`Element`]s in
//! a frame have been prepainted, we send the resulting [`TreeUpdate`] object to
//! the adapter and the screen reader can announce the changes.
//!
//! #### Synthetic children
//!
//! Additionally, some nodes can register "synthetic children" using
//! [`Element::a11y_synthetic_children`]. Normally, one accesskit node is pushed
//! for every [`Element`] with a role and id. However, sometimes a single
//! element may want to produce many accesskit nodes. These extra nodes are
//! referred to as "synthetic children" of the element providing a non-default
//! [`Element::a11y_synthetic_children`] implementation.
//!
//! The user is provided a builder-style API using [`A11ySubtreeBuilder`], which
//! allows them to create push nodes that are children of the current node, as
//! well as modify the current node itself.
//!
//! GPUI calls this callback *after* prepainting (and just before popping the
//! corresponding element), since this step may need prepaint information to be
//! available. In the future, we may want to add prepaint information more
//! generally to [`Element::write_a11y_info`], but for now that's not necessary.
//!
//! ### Responding to actions
//!
//! On adapter creation, we provide a callback to the adapter, which can be used
//! to dispatch actions. This callback forwards to [`A11y::action_listeners`], a
//! mapping from [`NodeId`]s to action handlers (basically just `Box<dyn
//! Fn()>`).
//!
//! This is populated in:
//! - [`Window::on_a11y_action`], which is called by:
//! - [`Interactivity::paint`], which is called by:
//! - [`StatefulInteractiveElement::on_a11y_action`], which is a public-facing API
//!
//! These are cleared at the start of a frame, and re-populated during painting.
//!
//! ### Cached views
//!
//! A cached view that hits its cache is neither prepainted nor painted, so
//! none of the above runs for its subtree. To keep it in the tree, every
//! builder step is also appended to a per-frame history of [`A11yRecord`]s
//! (nodes, focusables, bounds, active descendants), and every action listener
//! to a per-frame list. `Window::prepaint_index` and `Window::paint_index`
//! note how long both were, and `Window::reuse_prepaint` and
//! `Window::reuse_paint` replay the previous frame's range into the current
//! one, as they do for the scene, hitboxes and tab stops. Nodes are cloned
//! from the history; action listeners, which cannot be cloned, are moved, as
//! mouse listeners are.
//!
//! [`NodeId`]: accesskit::NodeId

use crate::*;

pub(crate) mod debug;

use crate::{App, Bounds, FocusId, GlobalElementId, Pixels, SharedString, Window};
use accesskit::{Action, NodeId, TreeUpdate};
use collections::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

/// The fixed AccessKit node ID used for the root of every window's a11y tree.
pub(crate) const ROOT_NODE_ID: NodeId = NodeId(0);

/// A listener for an accessibility action on a specific node.
pub(crate) type A11yActionListener =
    Box<dyn FnMut(Option<&accesskit::ActionData>, &mut Window, &mut App) + 'static>;

/// Per-window accessibility state.
///
/// Manages the AccessKit tree that is built each frame and the mappings
/// needed to dispatch incoming action requests back to the right elements.
pub(crate) struct A11y {
    /// Whether accessibility has been [forcibly disabled] for this window.
    ///
    /// [forcibly disabled]: crate::Application::new_inaccessible
    force_disabled: bool,
    /// Whether a11y features have been requested by the system.
    ///
    /// Updated by AccessKit using callbacks provided to the adapter. Can change
    /// halfway through a frame.
    active_flag: Arc<AtomicBool>,
    /// Whether a11y features are active for *this specific frame*.
    ///
    /// At the start of each frame, we load [`Self::active_flag`] (using
    /// [`Self::sync_active_flag`]) and use this to determine whether we
    /// should construct a [`TreeUpdate`] for this frame. It's important that
    /// this value is stable within a frame, because the builder API exposed by
    /// this type maintains a stack of nodes and each must be pushed and popped
    /// exactly once.
    ///
    /// At the end of the frame, we re-call [`Self::sync_active_flag`] to
    /// determine whether we should actually send the finished [`TreeUpdate`].
    active_this_frame: bool,
    pub(crate) nodes: A11yNodeBuilder,
    pub(crate) focus_ids: FxHashMap<NodeId, FocusId>,
    pub(crate) node_bounds: FxHashMap<NodeId, Bounds<Pixels>>,
    /// This frame's action listeners, in registration order. A listener is
    /// `None` while it runs (see `Window::handle_a11y_action`).
    pub(crate) action_listeners: Vec<(NodeId, Action, Option<A11yActionListener>)>,
    /// The previous frame's action listeners, which a cached view moves into
    /// [`Self::action_listeners`] when it reuses its paint.
    rendered_action_listeners: Vec<(NodeId, Action, Option<A11yActionListener>)>,
    /// Forces [`Self::is_active`] on, so tests can build and inspect the tree
    /// without a platform adapter.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) forced_active: bool,
    /// The window's title, used to label the root node so assistive
    /// technology can tell windows apart.
    window_title: Option<SharedString>,
    /// The focus id we most recently reported as having no accessibility node,
    /// used to log at most once per focus change rather than every frame.
    last_focus_without_node: Option<FocusId>,
    /// Whether the previous frame was built with accessibility active, so its
    /// history covers every cached view.
    history_complete: bool,
    /// Whether this frame's focus was reported on an ancestor of the
    /// focused element (see [`Self::register_focusable`]).
    focus_is_fallback: bool,
    /// Retains the last tree update (and, in debug builds, per-node provenance)
    /// so it can be dumped via [`crate::Window::debug_a11y_tree_json`].
    debug: debug::A11yDebug,
    /// Maps a view's [`EntityId`] to its `Render` type name
    #[cfg(debug_assertions)]
    pub(crate) view_type_names: FxHashMap<EntityId, &'static str>,
}

impl A11y {
    pub(crate) fn new(
        active_flag: Arc<AtomicBool>,
        force_disabled: bool,
        window_title: Option<SharedString>,
    ) -> Self {
        Self {
            force_disabled,
            active_flag,
            active_this_frame: false,
            nodes: A11yNodeBuilder::new(),
            focus_ids: FxHashMap::default(),
            node_bounds: FxHashMap::default(),
            action_listeners: Vec::new(),
            rendered_action_listeners: Vec::new(),
            #[cfg(any(test, feature = "test-support"))]
            forced_active: false,
            window_title,
            last_focus_without_node: None,
            history_complete: false,
            focus_is_fallback: false,
            debug: debug::A11yDebug::default(),
            #[cfg(debug_assertions)]
            view_type_names: FxHashMap::default(),
        }
    }

    /// Logs (once per focus change) that the focused element is not exposed to
    /// assistive technology because it has no accessibility node. When this
    /// happens, screen readers fall back to announcing the whole window instead
    /// of the focused element. The fix is to give the element both an
    /// `.id(...)` and a `.role(...)`.
    pub(crate) fn note_focus_without_node(
        &mut self,
        focus_id: FocusId,
        path: &GlobalElementId,
        reason: &str,
    ) {
        if self.last_focus_without_node != Some(focus_id) {
            self.last_focus_without_node = Some(focus_id);
            log::info!(
                "a11y: focused element {path} ({focus_id:?}) has no accessibility node \
                 ({reason}); assistive technology will announce the whole window \
                 instead. Give it both an `.id(...)` and a `.role(...)` to expose it."
            );
        }
    }

    pub(crate) fn set_window_title(&mut self, title: impl Into<SharedString>) {
        self.window_title = Some(title.into());
    }

    /// Ensures that [`Self::is_active`] returns up to date information.
    ///
    /// See the docs for [`Self::active_flag`] and [`Self::active_this_frame`]
    /// for more commentary.
    pub(crate) fn sync_active_flag(&mut self) {
        #[cfg(any(test, feature = "test-support"))]
        let forced = self.forced_active;
        #[cfg(not(any(test, feature = "test-support")))]
        let forced = false;
        self.active_this_frame =
            self.is_enabled() && (forced || self.active_flag.load(Ordering::SeqCst));
    }

    pub(crate) fn is_enabled(&self) -> bool {
        !self.force_disabled
    }

    pub(crate) fn is_active(&self) -> bool {
        self.active_this_frame
    }

    /// Records the window-relative bounds of `node_id`, used by the built-in
    /// Click fallback.
    pub(crate) fn set_node_bounds(&mut self, node_id: NodeId, bounds: Bounds<Pixels>) {
        self.nodes.records.push(A11yRecord::Bounds(node_id, bounds));
        self.node_bounds.insert(node_id, bounds);
    }

    /// Registers an element tracking the focus handle `focus_id`, and reports
    /// it as focused when `focused`. `node_id` is the element's node id, or
    /// `None` when it has no element id.
    ///
    /// An element without a role (or without an id) has no node of its own (a
    /// text input's inner editor, say). Its focus is then reported on the
    /// innermost node it is drawn inside, so assistive technology hears the
    /// control rather than the whole window; that node keeps its own focus
    /// handle, if it has one, for the built-in Focus action.
    pub(crate) fn register_focusable(
        &mut self,
        node_id: Option<NodeId>,
        focus_id: FocusId,
        path: GlobalElementId,
        focused: bool,
    ) {
        self.nodes
            .records
            .push(A11yRecord::Focusable(node_id, focus_id, path.clone()));
        let path = &path;
        let ancestor = self
            .nodes
            .current_id()
            .filter(|ancestor| *ancestor != ROOT_NODE_ID);
        let (target, fallback) = match (node_id, ancestor) {
            (Some(node_id), _) if self.nodes.has_node(node_id) => {
                self.focus_ids.insert(node_id, focus_id);
                (node_id, false)
            }
            (_, Some(ancestor)) => {
                self.focus_ids.entry(ancestor).or_insert(focus_id);
                (ancestor, true)
            }
            (Some(node_id), None) => {
                self.focus_ids.insert(node_id, focus_id);
                (node_id, false)
            }
            (None, None) => {
                if focused {
                    self.note_focus_without_node(focus_id, path, "it has no element id");
                }
                return;
            }
        };
        if !focused {
            return;
        }
        // Several elements can track the focused handle (a control and its
        // inner editor); a node of the element's own wins over a fallback,
        // and of two fallbacks the innermost node wins: a field's wrapper and
        // the editor inside its text input both fall back, and the input is
        // the control.
        if fallback {
            match self.nodes.focus {
                None => {
                    self.set_focus(target);
                    self.focus_is_fallback = true;
                }
                Some(current)
                    if self.focus_is_fallback
                        && current != target
                        && self.nodes.is_open(current) =>
                {
                    self.nodes.focus = None;
                    self.set_focus(target);
                }
                Some(_) => {}
            }
        } else {
            if std::mem::take(&mut self.focus_is_fallback) {
                self.nodes.focus = None;
            }
            if !self.set_focus(target) {
                // The element registered a focus handle and an id, but never got a
                // node because it has no role, and no ancestor has one either.
                self.note_focus_without_node(focus_id, path, "it has an id but no role");
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn set_focusable(&mut self, node_id: NodeId, focus_id: FocusId) {
        self.focus_ids.insert(node_id, focus_id);
    }

    /// Report `node_id` as the currently-focused node, if it is present in the
    /// tree; returns whether it is.
    ///
    /// Must only be called once per frame.
    pub(crate) fn set_focus(&mut self, node_id: NodeId) -> bool {
        // A focused node must have been registered as focusable this frame.
        if !self.focus_ids.contains_key(&node_id) {
            if cfg!(debug_assertions) {
                panic!("set_focus called for a node that was not registered with set_focusable");
            } else {
                log::warn!(
                    "a11y: set_focus called for a node that was not registered with \
                     set_focusable ({node_id:?})"
                );
            }
        }
        if self.nodes.has_node(node_id) {
            // The focused element is properly exposed; reset the dedup so a
            // later focus on a node-less element logs again.
            self.last_focus_without_node = None;
            self.nodes.set_focus(node_id);
            true
        } else {
            false
        }
    }

    pub(crate) fn set_active_descendant(&mut self, node_id: NodeId) {
        self.nodes
            .records
            .push(A11yRecord::ActiveDescendant(node_id));
        // The active descendant must be a descendant of the focused container,
        // not the focused node itself.
        if self.nodes.node_is_focused(node_id) {
            if cfg!(debug_assertions) {
                panic!("set_active_descendant called on the focused node");
            } else {
                log::warn!("a11y: set_active_descendant called on the focused node ({node_id:?})");
            }
            return;
        }
        if self.nodes.has_node(node_id) && self.nodes.focus_is_ancestor_of_current() {
            self.nodes.set_active_descendant(node_id);
        }
    }

    /// The current length of this frame's builder history, for
    /// `Window::prepaint_index`.
    pub(crate) fn records_index(&self) -> usize {
        self.nodes.records.len()
    }

    /// The current number of this frame's action listeners, for
    /// `Window::paint_index`.
    pub(crate) fn action_listeners_index(&self) -> usize {
        self.action_listeners.len()
    }

    /// Replays the previous frame's builder steps in `range` (a cached view's
    /// prepaint) into this frame, attaching its subtree under the current
    /// node. `window_focus` is the window's focused handle: a replayed
    /// focusable that tracks it is reported as focused.
    pub(crate) fn reuse_records(&mut self, range: Range<usize>, window_focus: Option<FocusId>) {
        if !self.active_this_frame {
            return;
        }
        let mut records = std::mem::take(&mut self.nodes.rendered_records);
        if let Some(records) = records.get_mut(range) {
            // Whether each replayed push succeeded, so its pop is skipped when
            // it did not (a duplicate id), as `Drawable::prepaint` does.
            let mut pushed: SmallVec<[bool; 16]> = SmallVec::new();
            for record in records {
                match record {
                    A11yRecord::Push(id) => {
                        pushed.push(self.nodes.push(*id, accesskit::Node::default()));
                    }
                    A11yRecord::Pop(node) => {
                        if pushed.pop() == Some(true) {
                            self.nodes.pop_with(std::mem::take(node));
                        }
                    }
                    A11yRecord::Leaf(id, node) => {
                        self.nodes.push_leaf(*id, std::mem::take(node));
                    }
                    A11yRecord::Bounds(id, bounds) => self.set_node_bounds(*id, *bounds),
                    A11yRecord::Focusable(id, focus_id, path) => {
                        self.register_focusable(
                            *id,
                            *focus_id,
                            path.clone(),
                            window_focus == Some(*focus_id),
                        );
                    }
                    A11yRecord::ActiveDescendant(id) => self.set_active_descendant(*id),
                    #[cfg(debug_assertions)]
                    A11yRecord::Info(id, info) => {
                        self.nodes.record_node_info(*id, std::mem::take(info));
                    }
                }
            }
            // A range that ends inside a node (it never should) leaves the
            // stack as it found it.
            while let Some(pushed) = pushed.pop() {
                if pushed {
                    self.nodes.pop();
                }
            }
        }
        self.nodes.rendered_records = records;
    }

    /// Moves the previous frame's action listeners in `range` (a cached view's
    /// paint) into this frame.
    pub(crate) fn reuse_action_listeners(&mut self, range: Range<usize>) {
        if !self.active_this_frame {
            return;
        }
        if let Some(listeners) = self.rendered_action_listeners.get_mut(range) {
            self.action_listeners.extend(
                listeners
                    .iter_mut()
                    .map(|(node_id, action, listener)| (*node_id, *action, listener.take())),
            );
        }
    }

    /// Registers `listener` for `action` on `node_id` for this frame.
    pub(crate) fn add_action_listener(
        &mut self,
        node_id: NodeId,
        action: Action,
        listener: A11yActionListener,
    ) {
        self.action_listeners
            .push((node_id, action, Some(listener)));
    }

    /// Clear per-frame state and push the root node to start a new frame.
    ///
    /// Returns whether the previous frame's history is complete. When it is
    /// not (accessibility was just activated), the caller must redraw every
    /// cached view rather than replay it.
    #[must_use]
    pub(crate) fn begin_frame(&mut self) -> bool {
        self.focus_ids.clear();
        self.node_bounds.clear();
        std::mem::swap(
            &mut self.action_listeners,
            &mut self.rendered_action_listeners,
        );
        self.action_listeners.clear();
        self.nodes.begin_frame(self.window_title.as_ref());
        self.focus_is_fallback = false;
        std::mem::replace(&mut self.history_complete, true)
    }

    /// Drops the recorded history of a frame drawn without accessibility, so
    /// no cached view replays a range from an older frame.
    pub(crate) fn clear_history(&mut self) {
        self.nodes.records.clear();
        self.nodes.rendered_records.clear();
        self.action_listeners.clear();
        self.rendered_action_listeners.clear();
        self.history_complete = false;
    }

    /// Finalize the tree and produce a [`TreeUpdate`] for the platform adapter.
    pub(crate) fn end_frame(&mut self, frame: debug::FrameDebugInfo) -> TreeUpdate {
        let update = self.nodes.finalize();
        self.debug.capture(
            &update,
            self.nodes.focus,
            self.nodes.active_descendant,
            self.window_title.as_ref(),
            frame,
        );
        #[cfg(debug_assertions)]
        self.debug.capture_node_info(&self.nodes.node_info);
        update
    }

    pub(crate) fn debug_tree_json(&self) -> Option<String> {
        self.debug.to_json()
    }

    /// The last tree update built, whether or not it was sent to a platform
    /// adapter.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn last_tree_update(&self) -> Option<&TreeUpdate> {
        self.debug.last_tree_update()
    }
}

/// One step of building a frame's accessibility tree, kept so a cached view
/// can replay its subtree in the next frame (see the module docs).
pub(crate) enum A11yRecord {
    /// A node was pushed and became the current node.
    Push(NodeId),
    /// The current node was popped; this is its final content. Its children
    /// are rebuilt by the replay.
    Pop(accesskit::Node),
    /// A leaf (synthetic child) was added under the current node.
    Leaf(NodeId, accesskit::Node),
    Bounds(NodeId, Bounds<Pixels>),
    /// An element tracking a focus handle (see [`A11y::register_focusable`]), with its element
    /// path (its own id, or its ancestors' when it has none).
    Focusable(Option<NodeId>, FocusId, GlobalElementId),
    ActiveDescendant(NodeId),
    #[cfg(debug_assertions)]
    Info(NodeId, debug::NodeDebugInfo),
}

/// Builder API for synthetic children. See the docs for
/// [`Element::a11y_synthetic_children`].
pub struct A11ySubtreeBuilder<'a> {
    parent_id: NodeId,
    nodes: &'a mut A11yNodeBuilder,
    /// Provenance of the real element whose `a11y_synthetic_children` is
    /// running.
    #[cfg(debug_assertions)]
    creator: debug::NodeCreator,
}

impl<'a> A11ySubtreeBuilder<'a> {
    pub(crate) fn new(parent_id: NodeId, nodes: &'a mut A11yNodeBuilder) -> Self {
        Self {
            parent_id,
            nodes,
            #[cfg(debug_assertions)]
            creator: debug::NodeCreator::default(),
        }
    }

    #[cfg(debug_assertions)]
    pub(crate) fn with_creator(mut self, creator: debug::NodeCreator) -> Self {
        self.creator = creator;
        self
    }

    /// Derive a [`NodeId`] for a synthetic child.
    ///
    /// The generated ID is based on the hash of `key`, as well as the parent's
    /// ID. This means that `key`s must be unique within the same
    /// [`Element::a11y_synthetic_children`] call, but may be duplicated across
    /// different calls.
    pub fn synthetic_node_id(&self, key: impl Hash) -> NodeId {
        let mut hasher = std::hash::DefaultHasher::default();
        self.parent_id.0.hash(&mut hasher);
        key.hash(&mut hasher);
        NodeId(hasher.finish())
    }

    /// Append a synthetic leaf node as a child of this element's node.
    ///
    /// Returns `false` if a node with this id is already present in the tree,
    /// in which case the node is discarded.
    pub fn push_child(&mut self, id: NodeId, node: accesskit::Node) -> bool {
        let pushed = self.nodes.push_leaf(id, node);
        #[cfg(debug_assertions)]
        if pushed {
            self.nodes.record_node_info(
                id,
                debug::NodeDebugInfo {
                    synthetic: true,
                    view: self.creator.view,
                    element_id: self.creator.element_id.clone(),
                    source_location: self.creator.source_location,
                },
            );
        }
        pushed
    }

    /// A mutable reference to the parent node.
    pub fn parent_node(&mut self) -> &mut accesskit::Node {
        self.nodes
            .current_node_mut()
            .expect("A11ySubtreeBuilder exists only while its element's node is on the stack")
    }
}

pub(crate) struct A11yNodeBuilder {
    ids_stack: SmallVec<[NodeId; 16]>,
    nodes_stack: SmallVec<[accesskit::Node; 16]>,
    /// This is the exact type required by accesskit, so we can't just make it a
    /// `HashMap<NodeId, Node>` to remove the need for `seen_ids`
    all_nodes: Vec<(NodeId, accesskit::Node)>,
    seen_ids: FxHashSet<NodeId>,
    /// The node that GPUI considers focused. Note that this may be different to
    /// what is reported to accesskit - see [`Self::active_descendant`]
    focus: Option<NodeId>,
    /// If a node calls `.aria_active_descendant()`, AND an ancestor is focused,
    /// override it as the focused node. This supports the "active descendant"
    /// pattern, which allows a focused container to act as if a descendant is
    /// focused.
    active_descendant: Option<NodeId>,
    #[cfg(debug_assertions)]
    node_info: FxHashMap<NodeId, debug::NodeDebugInfo>,
    /// This frame's builder steps (see [`A11yRecord`]).
    pub(crate) records: Vec<A11yRecord>,
    /// The previous frame's builder steps, replayed by cached views.
    pub(crate) rendered_records: Vec<A11yRecord>,
}

impl A11yNodeBuilder {
    fn new() -> Self {
        Self {
            ids_stack: SmallVec::new(),
            nodes_stack: SmallVec::new(),
            all_nodes: Vec::new(),
            seen_ids: FxHashSet::default(),
            focus: None,
            active_descendant: None,
            #[cfg(debug_assertions)]
            node_info: FxHashMap::default(),
            records: Vec::new(),
            rendered_records: Vec::new(),
        }
    }

    /// Records provenance for a node already pushed this frame. Debug builds only.
    #[cfg(debug_assertions)]
    pub(crate) fn record_node_info(&mut self, id: NodeId, info: debug::NodeDebugInfo) {
        self.records.push(A11yRecord::Info(id, info.clone()));
        self.node_info.insert(id, info);
    }

    #[must_use]
    fn can_push(&mut self, id: NodeId) -> bool {
        debug_assert!(!self.ids_stack.is_empty(), "node pushed before push_root");

        if !self.seen_ids.insert(id) {
            debug_assert!(
                false,
                "Duplicate a11y node id: {id:?}. In a release build, this node would be silently discarded from the a11y tree."
            );
            return false;
        }

        true
    }

    /// Push a new node onto the stack. It becomes a child of the current
    /// top-of-stack node.
    ///
    /// Returns `true` if the node was successfully pushed.
    pub(crate) fn push(&mut self, id: NodeId, node: accesskit::Node) -> bool {
        if !self.can_push(id) {
            return false;
        }

        if let Some(parent) = self.nodes_stack.last_mut() {
            parent.push_child(id);
        }
        self.ids_stack.push(id);
        self.nodes_stack.push(node);
        self.records.push(A11yRecord::Push(id));
        true
    }

    /// Add a leaf node as a child of the current top-of-stack node, without
    /// pushing it onto the stack. Semantically equivalent to a [`Self::push`]
    /// followed by a [`Self::pop`].
    ///
    /// Returns `true` if the node was successfully pushed.
    pub(crate) fn push_leaf(&mut self, id: NodeId, node: accesskit::Node) -> bool {
        if !self.can_push(id) {
            return false;
        }

        if let Some(parent) = self.nodes_stack.last_mut() {
            parent.push_child(id);
        }
        self.records.push(A11yRecord::Leaf(id, node.clone()));
        self.all_nodes.push((id, node));
        true
    }

    pub(crate) fn current_node_mut(&mut self) -> Option<&mut accesskit::Node> {
        self.nodes_stack.last_mut()
    }

    /// The innermost node on the stack (the root when none is open).
    pub(crate) fn current_id(&self) -> Option<NodeId> {
        self.ids_stack.last().copied()
    }

    /// Pop the current node off the stack and finalize it into the all_nodes
    /// list.
    pub(crate) fn pop(&mut self) {
        debug_assert!(self.ids_stack.len() > 1, "pop would remove the root node");

        if let (Some(id), Some(node)) = (self.ids_stack.pop(), self.nodes_stack.pop()) {
            self.records.push(A11yRecord::Pop(node.clone()));
            self.all_nodes.push((id, node));
        }
    }

    /// Replaces the current node's content with `node`, keeping the children
    /// added since it was pushed, then pops it. Used to replay a recorded pop.
    fn pop_with(&mut self, mut node: accesskit::Node) {
        if let Some(current) = self.nodes_stack.last_mut() {
            node.set_children(current.children().to_vec());
            *current = node;
        }
        self.pop();
    }

    /// Push the root node to start a new frame.
    fn begin_frame(&mut self, window_title: Option<&SharedString>) {
        self.all_nodes.clear();
        std::mem::swap(&mut self.records, &mut self.rendered_records);
        self.records.clear();
        self.ids_stack.clear();
        self.nodes_stack.clear();
        self.seen_ids.clear();
        #[cfg(debug_assertions)]
        self.node_info.clear();
        let mut root_node = accesskit::Node::new(accesskit::Role::Window);
        if let Some(title) = window_title {
            root_node.set_label(title.to_string());
        }

        self.ids_stack.push(ROOT_NODE_ID);
        self.nodes_stack.push(root_node);
        self.focus = None;
        self.active_descendant = None;
    }

    /// Returns whether a node with the given ID has been pushed in this frame.
    pub(crate) fn has_node(&self, id: NodeId) -> bool {
        id == ROOT_NODE_ID || self.seen_ids.contains(&id)
    }

    /// Whether `id` is on the stack: pushed and not yet popped, so the node
    /// being built now is inside it.
    fn is_open(&self, id: NodeId) -> bool {
        self.ids_stack.contains(&id)
    }

    /// Returns whether `id` is the node currently reported as focused.
    pub(crate) fn node_is_focused(&self, id: NodeId) -> bool {
        self.focus == Some(id)
    }

    pub(crate) fn focus_is_ancestor_of_current(&self) -> bool {
        let Some(focus) = self.focus else {
            return false;
        };

        // The current node is on top of the stack; everything below it is an
        // ancestor.
        let ancestor_count = self.ids_stack.len().saturating_sub(1);
        self.ids_stack[..ancestor_count].contains(&focus)
    }

    pub(crate) fn set_active_descendant(&mut self, id: NodeId) {
        if self
            .active_descendant
            .is_some_and(|existing| existing != id)
        {
            if cfg!(debug_assertions) {
                panic!("active descendant claimed by multiple nodes in one frame");
            } else {
                log::warn!(
                    "a11y: multiple nodes claimed the active descendant this frame; \
                     using last-wins ({id:?})"
                );
            }
        }
        self.active_descendant = Some(id);
    }

    pub(crate) fn set_focus(&mut self, id: NodeId) {
        if self.focus.is_some() {
            if cfg!(debug_assertions) {
                panic!("set_focus called more than once in a single frame");
            } else {
                log::warn!(
                    "a11y: set_focus called more than once in a single frame; \
                     using last-wins ({id:?})"
                );
            }
        }
        self.focus = Some(id);
    }

    fn finalize(&mut self) -> TreeUpdate {
        // Stack should contain only the root node
        debug_assert_eq!(self.ids_stack.len(), 1);
        debug_assert_eq!(self.ids_stack[0], ROOT_NODE_ID);

        if self.ids_stack.len() != 1 {
            log::error!(
                "a11y: Stack imbalance at end of frame: expected 1 (root), got {}. \
                 Some elements may have pushed without popping.",
                self.ids_stack.len()
            );
        }

        // Pop remaining nodes (should just be the root).
        while !self.ids_stack.is_empty() {
            if let (Some(id), Some(node)) = (self.ids_stack.pop(), self.nodes_stack.pop()) {
                self.all_nodes.push((id, node));
            }
        }

        let focus = match self.active_descendant {
            Some(id) if self.has_node(id) => id,
            Some(id) => {
                if cfg!(debug_assertions) {
                    panic!("active_descendant set to {id:?}, which is not in the tree");
                } else {
                    log::warn!("active_descendant set to {id:?}, which is not in the tree");
                    self.focus.unwrap_or(ROOT_NODE_ID)
                }
            }

            _ => self.focus.unwrap_or(ROOT_NODE_ID),
        };

        let nodes = std::mem::take(&mut self.all_nodes);
        let update = TreeUpdate {
            nodes,
            tree: Some(accesskit::TreeInfo::new(ROOT_NODE_ID)),
            tree_id: accesskit::TreeId::ROOT,
            focus,
        };

        Self::repair_tree_update(update)
    }

    /// Accesskit panics on invalid [`TreeUpdate`]s. This function defensively
    /// checks invariants that accesskit panics on, and tries to fix them.
    fn repair_tree_update(mut update: TreeUpdate) -> TreeUpdate {
        let node_ids: FxHashSet<NodeId> = update.nodes.iter().map(|(id, _)| *id).collect();

        // Focus must point to a node in the tree.
        if !node_ids.contains(&update.focus) {
            log::error!(
                "a11y: Focused node {:?} is not in the tree ({} nodes). \
                 Falling back to root. This is a bug in the a11y tree builder.",
                update.focus,
                update.nodes.len()
            );
            update.focus = ROOT_NODE_ID;
        }

        // Every child reference must point to a node in the update.
        for (id, node) in &mut update.nodes {
            let has_invalid_child = node
                .children()
                .iter()
                .any(|child_id| !node_ids.contains(child_id));
            if has_invalid_child {
                let children = node.children();
                let invalid_count = children
                    .iter()
                    .filter(|child_id| !node_ids.contains(child_id))
                    .count();
                log::error!(
                    "a11y: Node {:?} references {} children not present in the tree. \
                     Stripping invalid child references.",
                    id,
                    invalid_count
                );
                let valid: Vec<NodeId> = children
                    .iter()
                    .copied()
                    .filter(|child_id| node_ids.contains(child_id))
                    .collect();
                node.set_children(valid);
            }
        }

        update
    }
}

#[cfg(test)]
mod window_tests;

#[cfg(test)]
mod tests {
    // Import specific items rather than glob-importing `super`, which would pull
    // in gpui's own `test` attribute macro and shadow the standard one.
    use super::{A11y, A11yNodeBuilder, ROOT_NODE_ID};
    use crate::{FocusId, GlobalElementId};
    use accesskit::{NodeId, Role};
    use std::sync::{Arc, atomic::AtomicBool};

    fn test_node() -> accesskit::Node {
        accesskit::Node::new(Role::GenericContainer)
    }

    fn new_builder() -> A11yNodeBuilder {
        let mut builder = A11yNodeBuilder::new();
        builder.begin_frame(None);
        builder
    }

    fn new_a11y() -> A11y {
        let mut a11y = A11y::new(Arc::new(AtomicBool::new(true)), false, None);
        let _ = a11y.begin_frame();
        a11y
    }

    #[test]
    fn accessibility_enabled_is_independent_of_activation() {
        for force_disabled in [false, true] {
            for active in [false, true] {
                let mut a11y = A11y::new(Arc::new(AtomicBool::new(active)), force_disabled, None);
                a11y.sync_active_flag();

                assert_eq!(a11y.is_enabled(), !force_disabled);
                assert_eq!(a11y.is_active(), !force_disabled && active);
            }
        }
    }

    #[test]
    fn active_descendant_honored_when_container_focused() {
        let mut builder = new_builder();
        let container = NodeId(1);
        let item = NodeId(2);

        assert!(builder.push(container, test_node()));
        builder.set_focus(container);
        assert!(builder.push(item, test_node()));

        // The item is on top of the stack; the focused container is its
        // ancestor, so the claim is honored.
        assert!(builder.focus_is_ancestor_of_current());
        builder.set_active_descendant(item);

        builder.pop(); // item
        builder.pop(); // container
        let update = builder.finalize();
        assert_eq!(update.focus, item);
    }

    #[test]
    fn active_descendant_honored_for_deep_descendant() {
        let mut builder = new_builder();
        let container = NodeId(1);
        let group = NodeId(2);
        let item = NodeId(3);

        assert!(builder.push(container, test_node()));
        builder.set_focus(container);
        assert!(builder.push(group, test_node()));
        assert!(builder.push(item, test_node()));

        // The item is a grandchild of the focused container; depth doesn't
        // matter, the focused ancestor is still on the stack.
        assert!(builder.focus_is_ancestor_of_current());
        builder.set_active_descendant(item);

        builder.pop(); // item
        builder.pop(); // group
        builder.pop(); // container
        let update = builder.finalize();
        assert_eq!(update.focus, item);
    }

    #[test]
    fn active_descendant_ignored_when_focus_in_other_subtree() {
        let mut builder = new_builder();
        let focused_container = NodeId(1);
        let focused_leaf = NodeId(2);
        let other_container = NodeId(3);
        let other_item = NodeId(4);

        // First subtree holds real focus.
        assert!(builder.push(focused_container, test_node()));
        assert!(builder.push(focused_leaf, test_node()));
        builder.set_focus(focused_leaf);
        builder.pop(); // focused_leaf
        builder.pop(); // focused_container

        // Second subtree: its item would claim the active descendant, but the
        // focus is not on any of its ancestors, so the gate rejects it.
        assert!(builder.push(other_container, test_node()));
        assert!(builder.push(other_item, test_node()));
        assert!(!builder.focus_is_ancestor_of_current());
        builder.pop(); // other_item
        builder.pop(); // other_container

        let update = builder.finalize();
        assert_eq!(update.focus, focused_leaf);
    }

    #[test]
    fn active_descendant_ignored_when_nothing_focused() {
        let mut builder = new_builder();
        let container = NodeId(1);
        let item = NodeId(2);

        assert!(builder.push(container, test_node()));
        assert!(builder.push(item, test_node()));

        // Nothing is focused (focus defaults to the root window node), so the
        // gate rejects the claim.
        assert!(!builder.focus_is_ancestor_of_current());
        builder.pop();
        builder.pop();

        let update = builder.finalize();
        assert_eq!(update.focus, ROOT_NODE_ID);
    }

    #[test]
    fn regular_focus_used_when_no_active_descendant() {
        let mut builder = new_builder();
        let focused = NodeId(1);

        assert!(builder.push(focused, test_node()));
        builder.set_focus(focused);
        builder.pop();

        let update = builder.finalize();
        assert_eq!(update.focus, focused);
    }

    #[test]
    fn focus_is_ancestor_excludes_self_and_non_ancestors() {
        let mut builder = new_builder();
        let container = NodeId(1);
        let item = NodeId(2);

        assert!(builder.push(container, test_node()));
        builder.set_focus(container);

        // With the focused container itself on top, it is not its own (strict)
        // ancestor, so the gate is false.
        assert!(!builder.focus_is_ancestor_of_current());

        assert!(builder.push(item, test_node()));
        // Now the focused container is a strict ancestor of the item on top.
        assert!(builder.focus_is_ancestor_of_current());

        builder.pop();
        builder.pop();
    }

    // The double-claim guard panics only in debug builds; in release it falls
    // back to last-wins with a warning.
    #[test]
    #[cfg_attr(
        debug_assertions,
        should_panic(expected = "active descendant claimed by multiple nodes")
    )]
    fn multiple_active_descendant_claims_panic_in_debug() {
        let mut builder = new_builder();
        builder.set_active_descendant(NodeId(1));
        builder.set_active_descendant(NodeId(2));
    }

    // Setting focus twice in one frame means two elements both claimed window
    // focus; that panics in debug and falls back to last-wins in release.
    #[test]
    #[cfg_attr(
        debug_assertions,
        should_panic(expected = "set_focus called more than once")
    )]
    fn setting_focus_twice_panics_in_debug() {
        let mut builder = new_builder();
        builder.set_focus(NodeId(1));
        builder.set_focus(NodeId(2));
    }

    // Focusing a node that was never registered as focusable is a bug: panic in
    // debug, warn in release.
    #[test]
    #[cfg_attr(
        debug_assertions,
        should_panic(expected = "was not registered with set_focusable")
    )]
    fn set_focus_without_set_focusable() {
        let mut a11y = new_a11y();
        let node = NodeId(1);
        assert!(a11y.nodes.push(node, test_node()));
        // set_focusable was never called for `node`.
        a11y.set_focus(node);
    }

    // The focused node cannot also be its own active descendant: panic in
    // debug, warn in release.
    #[test]
    #[cfg_attr(debug_assertions, should_panic(expected = "on the focused node"))]
    fn set_active_descendant_on_focused_node() {
        let mut a11y = new_a11y();
        let node = NodeId(1);
        assert!(a11y.nodes.push(node, test_node()));
        a11y.set_focusable(node, FocusId::default());
        a11y.set_focus(node);
        a11y.set_active_descendant(node);
    }

    // Two sibling children of a focused container both claim the active
    // descendant (both pass the focus gate). The second claim is a bug: panic
    // in debug, last-wins + warn in release.
    #[test]
    #[cfg_attr(
        debug_assertions,
        should_panic(expected = "active descendant claimed by multiple nodes")
    )]
    fn two_siblings_claiming_active_descendant() {
        let mut a11y = new_a11y();
        let container = NodeId(1);
        let first = NodeId(2);
        let second = NodeId(3);

        assert!(a11y.nodes.push(container, test_node()));
        a11y.set_focusable(container, FocusId::default());
        a11y.set_focus(container);

        assert!(a11y.nodes.push(first, test_node()));
        a11y.set_active_descendant(first);
        a11y.nodes.pop(); // first

        assert!(a11y.nodes.push(second, test_node()));
        a11y.set_active_descendant(second);
        a11y.nodes.pop(); // second

        a11y.nodes.pop(); // container
    }

    // Node A is focused; node C (a child of the unfocused node B) claims the
    // active descendant. The final tree must still report A as focused.
    #[test]
    fn active_descendant_in_unfocused_subtree_keeps_real_focus() {
        let mut a11y = new_a11y();
        let a = NodeId(1);
        let b = NodeId(2);
        let c = NodeId(3);

        assert!(a11y.nodes.push(a, test_node()));
        a11y.set_focusable(a, FocusId::default());
        a11y.set_focus(a);
        a11y.nodes.pop(); // a

        assert!(a11y.nodes.push(b, test_node()));
        assert!(a11y.nodes.push(c, test_node()));
        a11y.set_active_descendant(c);
        a11y.nodes.pop(); // c
        a11y.nodes.pop(); // b

        let update = a11y.end_frame(Default::default());
        assert_eq!(update.focus, a);
    }

    // An element with a focus handle but no node (no role) reports focus on
    // the innermost node it is drawn inside.
    #[test]
    fn focus_on_an_element_without_a_node_falls_back_to_its_ancestor() {
        let mut a11y = new_a11y();
        let parent = NodeId(1);
        let child_without_node = NodeId(2);

        assert!(a11y.nodes.push(parent, test_node()));
        a11y.register_focusable(
            Some(child_without_node),
            FocusId::default(),
            GlobalElementId::default(),
            true,
        );
        a11y.nodes.pop(); // parent

        let update = a11y.end_frame(Default::default());
        assert_eq!(update.focus, parent);
    }

    // A field's wrapper and the editor inside its text input both track the
    // input's handle without a node of their own: focus lands on the text
    // input, the innermost node, not on the field around it.
    #[test]
    fn of_two_fallbacks_the_innermost_node_wins() {
        let mut a11y = new_a11y();
        let field = NodeId(1);
        let wrapper = NodeId(2);
        let input = NodeId(3);
        let editor = NodeId(4);
        let focus = FocusId::default();

        assert!(a11y.nodes.push(field, test_node()));
        a11y.register_focusable(Some(wrapper), focus, GlobalElementId::default(), true);
        assert!(a11y.nodes.push(input, test_node()));
        a11y.register_focusable(Some(editor), focus, GlobalElementId::default(), true);
        a11y.nodes.pop(); // input
        // A later fallback outside the chosen node does not take focus back.
        a11y.register_focusable(None, focus, GlobalElementId::default(), true);
        a11y.nodes.pop(); // field

        let update = a11y.end_frame(Default::default());
        assert_eq!(update.focus, input);
    }

    // With no ancestor node either, focus stays on the window.
    #[test]
    fn focus_without_any_node_stays_on_the_window() {
        let mut a11y = new_a11y();
        a11y.register_focusable(
            Some(NodeId(2)),
            FocusId::default(),
            GlobalElementId::default(),
            true,
        );

        let update = a11y.end_frame(Default::default());
        assert_eq!(update.focus, ROOT_NODE_ID);
    }
}
