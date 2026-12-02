//! Cached route views that stay whole for assistive technology.

use gpui::{
    AnyElement, Entity, IntoElement as _, Render, StyleRefinement, Styled as _, Window, div,
};
use gpui::{ParentElement as _, Refineable as _};

/// `view` as a cached element laid out at `style`, unless assistive technology is active.
///
/// A cached view that hits its cache is not painted again, and GPUI builds the accessibility
/// tree while painting, so a screen reader would lose the view's nodes on every frame it did not
/// re-render. While `window.is_a11y_active()` the view is drawn uncached instead, inside a div
/// with the same `style`: a correct tree at the cost of the view cache. GPUI refreshes the
/// window when accessibility turns on or off, so the next frame picks the other path.
#[must_use]
pub fn cached_unless_a11y<V: Render>(
    view: Entity<V>,
    style: StyleRefinement,
    window: &Window,
) -> AnyElement {
    if window.is_a11y_active() {
        let mut frame = div();
        frame.style().refine(&style);
        frame.child(view).into_any_element()
    } else {
        view.cached(style).into_any_element()
    }
}
