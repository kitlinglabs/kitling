//! The link to a harness maker's install page, for a harness not on this Mac.
//!
//! Kitling never runs an installer: the maker's page says how, and once the harness is
//! installed and opened, detection finds it.

use domain::harness::HarnessId;
use gpui::{IntoElement, ParentElement as _, SharedString};
use gpui_component::{
    Icon, IconName, Sizable as _,
    button::{Button, ButtonVariants as _},
};

pub const GET_IT: &str = "Get it";

#[must_use]
pub fn install_link_label(harness_name: &str) -> String {
    format!("Get {harness_name}, opens in your browser")
}

#[must_use]
pub fn install_link(place: &str, harness: HarnessId, url: &'static str) -> impl IntoElement {
    let name = runtime::harness_catalog::display_name(harness);
    Button::new(SharedString::from(format!(
        "{place}-install-{}",
        harness.wire_value()
    )))
    .link()
    .label(GET_IT)
    .child(Icon::new(IconName::ExternalLink).xsmall())
    .accessibility_label(install_link_label(name))
    .tooltip(url)
    .on_click(move |_, _, cx| cx.open_url(url))
}
