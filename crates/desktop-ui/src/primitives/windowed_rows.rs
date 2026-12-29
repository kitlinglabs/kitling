//! Equal-height rows inside a page that scrolls them together with other content.
//!
//! A long list draws only the rows near what shows, so its cost doesn't grow with its length;
//! `uniform_list` can't do that here, since it draws every row unless it is the scroll area
//! itself.

use gpui::{
    AnyElement, App, AvailableSpace, Bounds, Element, ElementId, FocusHandle, GlobalElementId,
    InspectorElementId, IntoElement, LayoutId, Pixels, ScrollHandle, Style, Window, point, px,
    relative, size,
};
use std::collections::BTreeSet;
use std::ops::Range;

/// A list this short draws whole, so assistive technology reads all of it.
const DRAWN_WHOLE: usize = 60;
/// Rows drawn past each edge of what shows.
const OVERDRAW: usize = 8;

type RenderRow = Box<dyn Fn(usize, &mut Window, &mut App) -> AnyElement>;

/// `count` rows, each `row_height` tall, on the page `scroll` scrolls. `row` must draw a row of
/// that height.
///
/// The keyboard reaches every row: the first, the last, and those beside the focused one are
/// always drawn, so Tab and Shift-Tab always have the next row to move to, and the page scrolls
/// to the one they land on.
pub struct WindowedRows {
    id: ElementId,
    count: usize,
    row_height: Pixels,
    scroll: ScrollHandle,
    row: RenderRow,
}

pub fn windowed_rows(
    id: impl Into<ElementId>,
    count: usize,
    row_height: Pixels,
    scroll: &ScrollHandle,
    row: impl Fn(usize, &mut Window, &mut App) -> AnyElement + 'static,
) -> WindowedRows {
    WindowedRows {
        id: id.into(),
        count,
        row_height,
        scroll: scroll.clone(),
        row: Box::new(row),
    }
}

/// The rows drawn in the last frame, each with the handle that tells whether it holds focus.
#[derive(Default)]
struct DrawnRows {
    rows: Vec<(usize, FocusHandle)>,
    focused: Option<usize>,
}

/// How far to move a page showing `page` so that all of `row` shows, both in window pixels.
fn distance_into_view(row: Range<Pixels>, page: Range<Pixels>) -> Pixels {
    if row.start < page.start {
        page.start - row.start
    } else if row.end > page.end {
        page.end - row.end
    } else {
        px(0.)
    }
}

/// The rows whose place is within `visible`, in pixels from the top of the first.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "a float cast saturates: above the first row is 0, and `min` bounds the rest"
)]
fn rows_within(visible: Range<f32>, row_height: f32, count: usize) -> Range<usize> {
    let start = (visible.start / row_height).floor() as usize;
    let end = (visible.end / row_height).ceil() as usize;
    start.min(count)..end.min(count)
}

fn rows_to_draw(shown: Range<usize>, focused: Option<usize>, count: usize) -> BTreeSet<usize> {
    if count <= DRAWN_WHOLE {
        return (0..count).collect();
    }
    let near = shown.start.saturating_sub(OVERDRAW)..(shown.end + OVERDRAW).min(count);
    let beside_focus = focused.map_or(0..0, |row| row.saturating_sub(1)..(row + 2).min(count));
    near.chain(beside_focus).chain([0, count - 1]).collect()
}

impl Element for WindowedRows {
    type RequestLayoutState = ();
    type PrepaintState = Vec<AnyElement>;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = (self.row_height * self.count).into();
        style.flex_shrink = 0.;
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (): &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let Some(id) = global_id else {
            return Vec::new();
        };
        let mask = window.content_mask().bounds;
        let shown = rows_within(
            f32::from(mask.top() - bounds.top())..f32::from(mask.bottom() - bounds.top()),
            f32::from(self.row_height),
            self.count,
        );
        window.with_element_state(id, |last: Option<DrawnRows>, window| {
            let last = last.unwrap_or_default();
            let focused = last
                .rows
                .iter()
                .find(|(_, focus)| focus.contains_focused(window, cx))
                .map(|(row, _)| *row);
            // Only when the keyboard moved focus: a click must not move the row under the
            // pointer, and a page scrolled away from the focused row stays where it was put.
            if let Some(row) = focused
                && last.focused != focused
                && window.last_input_was_keyboard()
            {
                let top = bounds.top() + self.row_height * row;
                let page = self.scroll.bounds();
                let distance =
                    distance_into_view(top..top + self.row_height, page.top()..page.bottom());
                if distance != px(0.) {
                    self.scroll
                        .set_offset(self.scroll.offset() + point(px(0.), distance));
                    window.defer(cx, |window, _| window.refresh());
                }
            }
            let mut rows = Vec::new();
            let mut drawn = Vec::new();
            for row in rows_to_draw(shown, focused, self.count) {
                let focus = last
                    .rows
                    .iter()
                    .find(|(last, _)| *last == row)
                    .map_or_else(|| cx.focus_handle(), |(_, focus)| focus.clone());
                let mut element = FocusScope {
                    focus: focus.clone(),
                    child: (self.row)(row, window, cx),
                }
                .into_any_element();
                element.layout_as_root(
                    size(
                        AvailableSpace::Definite(bounds.size.width),
                        AvailableSpace::MinContent,
                    ),
                    window,
                    cx,
                );
                element.prepaint_at(
                    bounds.origin + point(px(0.), self.row_height * row),
                    window,
                    cx,
                );
                rows.push(element);
                drawn.push((row, focus));
            }
            (
                rows,
                DrawnRows {
                    rows: drawn,
                    focused,
                },
            )
        })
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        (): &mut Self::RequestLayoutState,
        rows: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        for row in rows {
            row.paint(window, cx);
        }
    }
}

/// Marks where focus is without taking it: a tracked `div` would be focused by a click.
struct FocusScope {
    focus: FocusHandle,
    child: AnyElement,
}

impl Element for FocusScope {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        (): &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) {
        window.set_focus_handle(&self.focus, cx);
        self.child.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        (): &mut Self::RequestLayoutState,
        (): &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_partly_shown_row_counts_as_shown() {
        assert_eq!(rows_within(0.0..100., 40., 500), 0..3);
        assert_eq!(rows_within(39.0..41., 40., 500), 0..2);
        assert_eq!(rows_within(40.0..80., 40., 500), 1..2);
    }

    #[test]
    fn a_list_scrolled_out_of_sight_shows_no_row() {
        assert!(rows_within(-500.0..-100., 40., 500).is_empty());
        assert!(rows_within(30_000.0..30_100., 40., 500).is_empty());
    }

    #[test]
    fn a_long_list_keeps_its_ends_and_the_rows_beside_focus() {
        let drawn = rows_to_draw(100..110, Some(300), 500);
        let expected = std::iter::once(0)
            .chain(92..118)
            .chain(299..302)
            .chain(std::iter::once(499))
            .collect::<BTreeSet<_>>();
        assert_eq!(drawn, expected);
        assert_eq!(rows_to_draw(0..0, None, 0), BTreeSet::new());
        assert_eq!(rows_to_draw(0..5, None, DRAWN_WHOLE).len(), DRAWN_WHOLE);
    }
}
