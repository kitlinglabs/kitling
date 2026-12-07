//! The link to a harness maker's install page, for a harness not on this Mac.
//!
//! Kitling never runs an installer: the maker's page says how, and once the harness is
//! installed and opened, detection finds it.

use desktop_ui::primitives::button::external_link;
use domain::harness::HarnessId;
use gpui::{IntoElement, SharedString};

pub const GET_IT: &str = "Get it";

#[must_use]
pub fn install_link_label(harness_name: &str) -> String {
    format!("Get {harness_name}, opens in your browser")
}

#[must_use]
pub fn install_link(place: &str, harness: HarnessId, url: &'static str) -> impl IntoElement {
    let name = runtime::harness_catalog::display_name(harness);
    external_link(
        SharedString::from(format!("{place}-install-{}", harness.wire_value())),
        GET_IT,
        url,
    )
    .accessibility_label(install_link_label(name))
    .on_click(move |_, _, cx| cx.open_url(url))
}
