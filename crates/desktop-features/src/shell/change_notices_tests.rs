//! Integration tests of the notifications for changes nobody made in this window: an agent's
//! change (Undo puts back the version before it, What changed opens the Version history on that
//! version), and that none of them, nor a request, shows over Setup: they wait until Setup ends.
//! The whole shell runs on a temporary Library through the real supervisor, lanes and storage.

use super::*;
use crate::routes::library::library_changes::AGENT_CHANGE_WINDOW;
use crate::test_harness::{TempLibrary, open_library, settle_library};
use desktop_app::navigation::Route;
use domain::identifiers::{ResourceId, RevisionId};
use gpui::{SharedString, VisualTestContext};

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// `#[gpui::test]` functions return `()`: each scenario returns a `Result` and fails here.
fn check(result: TestResult) {
    if let Err(error) = result {
        panic!("{error}");
    }
}

/// A Library whose `backend` an agent changed: its version before and the one the change made.
struct Changed {
    library: TempLibrary,
    resource_id: ResourceId,
    before: RevisionId,
    after: RevisionId,
}

impl Changed {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let library = TempLibrary::new()?;
        let resource_id = library.create_skill("backend", "# Mine\n")?;
        let before = library.head(&resource_id)?;
        library.update_skill(&resource_id, "backend", "# Claude's\n", &before)?;
        let after = library.head(&resource_id)?;
        Ok(Self {
            library,
            resource_id,
            before,
            after,
        })
    }

    fn change(&self) -> runtime::outcomes::AgentChange {
        runtime::outcomes::AgentChange {
            resource_id: self.resource_id.clone(),
            name: "backend".to_owned(),
            agent: "claude-code".to_owned(),
            previous_revision_id: Some(self.before.clone()),
            revision_id: self.after.clone(),
            waiting_request_id: None,
        }
    }

    fn content(&self) -> Result<String, Box<dyn std::error::Error>> {
        Ok(
            storage::library_store::LibraryStore::open(self.library.path())?
                .authoritative_snapshot()?
                .resources
                .into_iter()
                .find(|resource| resource.id == self.resource_id)
                .map(|resource| resource.entrypoint_content.clone())
                .ok_or("no backend")?,
        )
    }
}

/// Reports `change` as the supervisor's agent change watcher does, then lets the gathering
/// window pass.
fn report(
    view: &Entity<KitlingDesktop>,
    change: runtime::outcomes::AgentChange,
    cx: &mut VisualTestContext,
) {
    let changes = view.read_with(cx, |view, cx| view.library.read(cx).changes().clone());
    changes.update(cx, |changes, cx| changes.receive_agent_change(change, cx));
    cx.executor().advance_clock(AGENT_CHANGE_WINDOW);
    settle_library(cx);
}

fn label_of(cx: &mut VisualTestContext, id: &str) -> Option<String> {
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
        desktop_ui::rendered_node(window, SharedString::from(id.to_owned()))
            .label()
            .map(str::to_owned)
    })
}

/// Clicks `id` on a freshly drawn frame. Notifications don't slide in during tests: the harness
/// turns on reduced motion.
fn click(cx: &mut VisualTestContext, id: &str) {
    let bounds = cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
        desktop_ui::rendered_node(window, SharedString::from(id.to_owned())).bounds()
    });
    cx.simulate_click(bounds.center(), gpui::Modifiers::default());
    settle_library(cx);
}

fn notice_count(cx: &mut VisualTestContext) -> usize {
    cx.update(|window, cx| {
        gpui_component::Root::read(window, cx)
            .notification
            .read(cx)
            .notifications()
            .len()
    })
}

/// "Claude changed backend" offers Undo, which puts back the version before the change, and
/// What changed.
#[gpui::test]
fn an_agent_change_offers_undo_which_restores_the_version_before(cx: &mut gpui::TestAppContext) {
    check((|| {
        let changed = Changed::new()?;
        let (view, cx) = open_library(cx, &changed.library);
        report(&view, changed.change(), cx);
        assert_eq!(notice_count(cx), 1);
        assert_eq!(
            label_of(cx, "change-notice-undo").as_deref(),
            Some("Undo: Claude changed backend")
        );
        assert_eq!(
            label_of(cx, "change-notice-what-changed").as_deref(),
            Some("What changed: Claude changed backend")
        );
        click(cx, "change-notice-undo");
        let back = changed.content()?;
        assert!(back.contains("Mine") && !back.contains("Claude"), "{back}");
        assert_eq!(
            changed.library.revision_count(&changed.resource_id)?,
            3,
            "Undo is a new version, so the agent's change stays in the history"
        );
        Ok(())
    })());
}

/// Undo after the skill changed again since the agent's change leaves that newer change alone:
/// it says the skill changed since and opens its Version history to go back from there.
#[gpui::test]
fn undo_after_a_newer_change_leaves_it_and_opens_the_history(cx: &mut gpui::TestAppContext) {
    check((|| {
        let changed = Changed::new()?;
        let (view, cx) = open_library(cx, &changed.library);
        report(&view, changed.change(), cx);
        changed.library.update_skill(
            &changed.resource_id,
            "backend",
            "# Mine, edited again\n",
            &changed.after,
        )?;
        click(cx, "change-notice-undo");
        let now = changed.content()?;
        assert!(
            now.contains("edited again"),
            "the newer change stays: {now}"
        );
        let (selected, history_open) = view.read_with(cx, |view, cx| {
            let route = view.resource_route.read(cx);
            (
                route.selected_id_cloned(cx),
                route.version_history().read(cx).is_open(),
            )
        });
        assert_eq!(selected, Some(changed.resource_id.clone()));
        assert!(
            history_open,
            "the Version history opens to go back from there"
        );
        Ok(())
    })());
}

/// What changed opens the skill's Version history with the version before the change selected.
#[gpui::test]
fn what_changed_opens_the_history_on_the_version_before(cx: &mut gpui::TestAppContext) {
    check((|| {
        let changed = Changed::new()?;
        let (view, cx) = open_library(cx, &changed.library);
        report(&view, changed.change(), cx);
        click(cx, "change-notice-what-changed");
        let (selected, history) = view.read_with(cx, |view, cx| {
            let route = view.resource_route.read(cx);
            let history = route.version_history().read(cx);
            (
                route.selected_id_cloned(cx),
                history
                    .is_open()
                    .then(|| history.selected_item().map(|item| item.revision_id.clone()))
                    .flatten(),
            )
        });
        assert_eq!(selected, Some(changed.resource_id.clone()));
        assert_eq!(history, Some(changed.before.clone()));
        Ok(())
    })());
}

/// While Setup shows, change notifications and requests wait; they show once Setup ends.
#[gpui::test]
fn notifications_wait_while_setup_shows(cx: &mut gpui::TestAppContext) {
    check((|| {
        let changed = Changed::new()?;
        let (view, cx) = open_library(cx, &changed.library);
        view.update_in(cx, |view, window, cx| {
            view.set_route(Route::Setup, window, cx);
        });
        report(&view, changed.change(), cx);
        let source =
            domain::upstream::ProposedSource::parse("https://github.com/acme/skills", None, None)?;
        let requests = view.read_with(cx, |view, cx| view.library.read(cx).requests().clone());
        requests.update(cx, |requests, cx| {
            requests.receive_test_proposals(
                vec![domain::content_proposal::ContentProposal {
                    id: "source".into(),
                    target_id: None,
                    base_etag: None,
                    title: "https://github.com/acme/skills".into(),
                    actor: "agent:claude-code".into(),
                    change: domain::content_proposal::ProposedChange::Source(source),
                    created_at: "2026-10-07T00:00:00Z".into(),
                    updated_at: "2026-10-07T00:00:00Z".into(),
                }],
                cx,
            );
        });
        settle_library(cx);
        assert_eq!(notice_count(cx), 0, "nothing shows over Setup");

        view.update_in(cx, |view, window, cx| {
            view.set_route(Route::Resources, window, cx);
        });
        settle_library(cx);
        assert_eq!(notice_count(cx), 2, "both show once Setup ends");
        Ok(())
    })());
}
