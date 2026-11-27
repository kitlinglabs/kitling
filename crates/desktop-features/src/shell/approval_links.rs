//! Links the app is asked to open: approval links (`kitling://approval/<id>`) and Discover links
//! (`kitling://discover/<owner>/<repository>[/<skill>]`).
//!
//! The bundle registers the scheme. Anyone can write such a link, so it only navigates: it brings
//! the window forward and shows a place, and the user still acts there. An approval link shows
//! where its decision is made (a skill's details, or Settings › Agent access); a link that names
//! nothing waiting says so in a notice. A Discover link shows a directory entry's page, where
//! Install is the user's to press; one the directory doesn't list says so. A `file://` URL of a
//! zip (Open With in Finder) opens the Install sheet for that shared skill, where Install is
//! the user's to press too. Any other URL is refused and logged, with no effect.

use crate::actions::{OpenApprovalLink, OpenDiscoverLink, OpenSharedSkill, RevealDiscover};
use crate::routes::search::global_search_route::GlobalSearchTarget;
use crate::shell::desktop_shell::KitlingDesktop;
use crate::shell::menu_bar::MenuBarHost;
use crate::shell::navigation::SettingsPage;
use desktop_app::navigation::Route;
use desktop_app::supervisor::approval_links::ApprovalPlace;
use domain::approval_link::{ApprovalLink, ApprovalLinkError};
use domain::discover_link::DiscoverLink;
use gpui::{App, Context, Window};
use gpui_component::{WindowExt as _, notification::Notification};

/// What the notice says when a link names nothing waiting.
pub(crate) const NOTHING_WAITING: &str =
    "Nothing is waiting for you. This was already decided, or the link is out of date.";

/// What the notice says when a link names a request already answered.
pub(crate) const ALREADY_DECIDED: &str =
    "This was already decided. Version history shows what changed.";

/// What the notice says when a Discover link names something the directory doesn't list.
pub(crate) const NOT_IN_DIRECTORY: &str =
    "Discover doesn't list this. The link may be out of date.";

/// Keys the nothing-waiting notice, so opening several stale links shows it once.
struct NothingWaitingNotice;

/// Keys the not-in-directory notice, so opening several stale links shows it once.
pub(crate) struct NotInDirectoryNotice;

/// A link the app opens.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum AppLink {
    Approval(ApprovalLink),
    Discover(DiscoverLink),
    /// A zip on this Mac, by its path.
    SharedSkill(std::path::PathBuf),
}

/// The zip a `file://` URL names, or `None` for any other URL. Only a local file URL (no host,
/// or `localhost`) whose path ends in `.zip` counts; its path is percent-decoded.
pub(crate) fn shared_skill_path(url: &str) -> Option<std::path::PathBuf> {
    let rest = url.strip_prefix("file://")?;
    let path = rest.strip_prefix("localhost").unwrap_or(rest);
    if !path.starts_with('/') || path.contains(['?', '#']) {
        return None;
    }
    let decoded = percent_decode(path)?;
    let path = std::path::PathBuf::from(decoded);
    crate::routes::library::install_sheet::is_zip(&path).then_some(path)
}

/// `text` with each `%XX` decoded, or `None` when an escape is malformed, decodes to a NUL, or
/// the result is not UTF-8.
fn percent_decode(text: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some((&byte, tail)) = rest.split_first() {
        if byte == b'%' {
            let hex = tail.get(..2)?;
            let value = u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok()?;
            if value == 0 {
                return None;
            }
            bytes.push(value);
            rest = &tail[2..];
        } else {
            bytes.push(byte);
            rest = tail;
        }
    }
    String::from_utf8(bytes).ok()
}

/// The links among `urls` the app opens; every other URL is logged and dropped.
pub(crate) fn app_links(urls: Vec<String>) -> Vec<AppLink> {
    urls.into_iter()
        .filter_map(|url| {
            if let Some(path) = shared_skill_path(&url) {
                return Some(AppLink::SharedSkill(path));
            }
            let link = match ApprovalLink::parse(&url) {
                Ok(link) => Ok(AppLink::Approval(link)),
                Err(ApprovalLinkError::NotAnApproval) => DiscoverLink::parse(&url)
                    .map(AppLink::Discover)
                    .map_err(|error| error.to_string()),
                Err(error) => Err(error.to_string()),
            };
            link.map_err(|error| tracing::warn!(%error, %url, "Kitling does not open this link"))
                .ok()
        })
        .collect()
}

/// Opens each link among `urls`, the URLs the platform asked the app to open: the window comes
/// forward and shows the place the link names.
pub fn open_urls(urls: Vec<String>, cx: &mut App) {
    for link in app_links(urls) {
        match link {
            AppLink::Approval(link) => MenuBarHost::show_in_window(&OpenApprovalLink(link), cx),
            AppLink::Discover(link) => MenuBarHost::show_in_window(&OpenDiscoverLink(link), cx),
            AppLink::SharedSkill(path) => {
                MenuBarHost::show_in_window(&OpenSharedSkill(path), cx);
            }
        }
    }
}

impl KitlingDesktop {
    /// Reads where `link`'s decision is made in this window's Library, then shows it
    /// ([`Self::show_approval_place`]).
    pub(crate) fn open_approval_link(
        &self,
        link: ApprovalLink,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.library
            .read(cx)
            .requests()
            .clone()
            .update(cx, |requests, cx| requests.open_link(link, cx));
    }

    /// Shows the page `link` names in Discover. Setup is never left for a link: one opened while
    /// it shows waits, and opens when Setup ends ([`Self::release_held_discover_link`]).
    pub(crate) fn open_discover_link(
        &mut self,
        link: DiscoverLink,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.route(cx) == Route::Setup {
            self.held_discover_link = Some(link);
            return;
        }
        let library = self.library.read(cx);
        let sources = library.sources().read(cx).statuses().to_vec();
        let picks = library.discover_picks().clone();
        // Showing Discover starts the directory's first read; the link waits for it.
        self.reveal_discover(&RevealDiscover, window, cx);
        picks.update(cx, |picks, cx| picks.open_link(link, sources, cx));
    }

    /// Opens a Discover link held while Setup showed, once it has ended.
    pub(crate) fn release_held_discover_link(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.route(cx) == Route::Setup {
            return;
        }
        if let Some(link) = self.held_discover_link.take() {
            self.open_discover_link(link, window, cx);
        }
    }

    /// Opens the Resource a link's answered request was about, saying it was decided.
    pub(crate) fn show_decided_approval(
        &mut self,
        resource_id: &domain::identifiers::ResourceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_global_search_target(
            GlobalSearchTarget::LibraryResource(resource_id.clone()),
            window,
            cx,
        );
        window.push_notification(
            Notification::info(ALREADY_DECIDED).id::<NothingWaitingNotice>(),
            cx,
        );
    }

    /// Shows where a link's decision is made, or a notice that nothing waits.
    pub(crate) fn show_approval_place(
        &mut self,
        place: &ApprovalPlace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match place {
            ApprovalPlace::Resource(resource_id) => self.open_global_search_target(
                GlobalSearchTarget::LibraryResource(resource_id.clone()),
                window,
                cx,
            ),
            ApprovalPlace::AgentSettings => {
                self.open_settings_page(SettingsPage::Agents, window, cx);
            }
            ApprovalPlace::NothingWaiting => window.push_notification(
                Notification::info(NOTHING_WAITING).id::<NothingWaitingNotice>(),
                cx,
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{AppLink, app_links};
    use domain::approval_link::ApprovalLink;
    use domain::discover_link::DiscoverLink;

    /// A `file://` URL of a zip opens its Install sheet, decoded; a file URL of anything else,
    /// on another host, or with a malformed escape is dropped like any other URL.
    #[test]
    fn a_file_url_of_a_zip_opens_its_install_sheet() {
        let links = app_links(vec![
            "file:///Users/ada/Downloads/Code%20Review.zip".to_owned(),
            "file://localhost/Users/ada/Downloads/notes.ZIP".to_owned(),
            "file:///Users/ada/Downloads/notes.md".to_owned(),
            "file://server/share/notes.zip".to_owned(),
            "file:///Users/ada/bad%2.zip".to_owned(),
            "file:///Users/ada/nul%00.zip".to_owned(),
            "https://example.com/notes.zip".to_owned(),
        ]);
        assert_eq!(
            links,
            [
                AppLink::SharedSkill("/Users/ada/Downloads/Code Review.zip".into()),
                AppLink::SharedSkill("/Users/ada/Downloads/notes.ZIP".into()),
            ]
        );
    }

    /// Approval and Discover links are opened; another scheme, another kitling:// link, or a
    /// malformed one is dropped, and the rest of the batch still opens.
    #[test]
    fn only_approval_and_discover_links_are_opened() {
        let links = app_links(vec![
            "https://example.com/approval/eval-budget".to_owned(),
            "kitling://skill/review".to_owned(),
            "kitling://approval/eval-budget/allow".to_owned(),
            "kitling://approval/eval%2Dbudget".to_owned(),
            "kitling://discover/acme".to_owned(),
            "kitling://discover/acme/kit?install=1".to_owned(),
            "kitling://approval/eval-budget".to_owned(),
            "kitling://approval/permissions.proposal-1".to_owned(),
            "kitling://discover/mattpocock/skills/grill-me".to_owned(),
        ]);
        let skill = DiscoverLink::new("mattpocock", "skills", Some("grill-me"))
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            links,
            [
                AppLink::Approval(ApprovalLink::EvalBudget),
                AppLink::Approval(ApprovalLink::Permissions("proposal-1".to_owned())),
                AppLink::Discover(skill),
            ]
        );
    }
}
