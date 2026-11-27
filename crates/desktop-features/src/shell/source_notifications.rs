//! The system notifications for what a daily source pass found, worded from the supervisor's
//! [`SourceNotice`]s, and the tags that route a click on one back to the skill it is about.

use domain::identifiers::UpstreamSourceId;
use engine::upstream::UpstreamSourceStatus;
use gpui::{App, SystemNotification};

use crate::routes::library::source_presenters;
use desktop_app::supervisor::sources::{SourceNotice, SourceNotifier};

/// Installs the notifier that shows the supervisor's source notices as system notifications
/// (in-window toasts where those are unavailable).
pub fn install(cx: &mut App) {
    cx.set_global(SourceNotifier(std::rc::Rc::new(|notice, cx| {
        crate::shell::notifications::show(notification(notice), cx);
    })));
}

fn notification(notice: &SourceNotice) -> SystemNotification {
    match notice {
        SourceNotice::Update { status, notice } => update_notification(status, notice),
        SourceNotice::NewPlugins(offer) => new_plugins_notification(offer),
    }
}

/// The id of a daily update notification's Show button, which shows the source's skill.
pub(crate) const SHOW_UPDATE_ACTION: &str = "kitling.notification.update";

/// Whether a system notification's tag is a daily update's: activating it shows the skill.
pub(crate) fn is_update_notification(tag: &str) -> bool {
    tag.starts_with(UPDATE_NOTIFICATION_PREFIX)
}

/// The tag prefix of a daily update's notification; the source id follows it.
const UPDATE_NOTIFICATION_PREFIX: &str = "kitling-update-";

/// The source a daily update's notification names, so its Show opens that source's skill.
pub(crate) fn update_notification_source(tag: &str) -> Option<UpstreamSourceId> {
    tag.strip_prefix(UPDATE_NOTIFICATION_PREFIX)
        .and_then(|id| UpstreamSourceId::try_new(id.to_owned()).ok())
}

/// The system notification for a source a daily pass left something waiting on (at most one
/// per source per day), with Show, which opens the skill it is about. It names the source by
/// its list name, never a self-declared source name.
pub(crate) fn update_notification(
    status: &UpstreamSourceStatus,
    notice: &runtime::sources::UpdateNotice,
) -> SystemNotification {
    let (title, body) = source_presenters::update_notice(
        &source_presenters::list_name(&status.source.kind),
        notice,
    );
    SystemNotification {
        tag: format!("{UPDATE_NOTIFICATION_PREFIX}{}", status.source.id).into(),
        title: title.into(),
        body: body.into(),
        actions: vec![gpui::SystemNotificationAction {
            id: SHOW_UPDATE_ACTION.into(),
            label: source_presenters::SHOW.into(),
        }],
    }
}

/// The notification for new plugins in a followed marketplace: "New plugins" and "acme/plugins:
/// deploy, lint", naming at most three, then how many more.
pub(crate) fn new_plugins_notification(
    offer: &runtime::marketplace_follows::NewPlugins,
) -> SystemNotification {
    SystemNotification {
        tag: format!(
            "kitling-marketplace-{}",
            engine::marketplace_follow::marketplace_key(&offer.catalog)
        )
        .into(),
        title: NEW_PLUGINS.into(),
        body: new_plugins_body(&offer.catalog.url.identity(), &offer.names).into(),
        actions: Vec::new(),
    }
}

/// The title of a new-plugins notification.
pub(crate) const NEW_PLUGINS: &str = "New plugins";

/// "acme/plugins: deploy, lint" or "acme/plugins: a, b, c and 2 more". Every name is remote text.
pub(crate) fn new_plugins_body(identity: &str, names: &[String]) -> String {
    const SHOWN: usize = 3;
    let shown = names
        .iter()
        .take(SHOWN)
        .map(|name| domain::trust::visible_text(name))
        .collect::<Vec<_>>()
        .join(", ");
    let more = names.len().saturating_sub(SHOWN);
    let identity = domain::trust::visible_text(identity);
    if more == 0 {
        format!("{identity}: {shown}")
    } else {
        format!("{identity}: {shown} and {more} more")
    }
}

#[cfg(test)]
mod tests {
    use super::new_plugins_body;

    #[test]
    fn the_body_names_up_to_three_plugins_then_counts_the_rest() {
        let names = |values: &[&str]| {
            values
                .iter()
                .map(|value| (*value).to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            new_plugins_body("github.com/acme/plugins", &names(&["deploy", "lint"])),
            "github.com/acme/plugins: deploy, lint"
        );
        assert_eq!(
            new_plugins_body(
                "github.com/acme/plugins",
                &names(&["a", "b", "c", "d", "e"])
            ),
            "github.com/acme/plugins: a, b, c and 2 more"
        );
    }
}
