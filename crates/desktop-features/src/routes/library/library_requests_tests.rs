use super::{LibraryRequests, Proposals, RequestArrived};
use desktop_app::supervisor::SupervisorRequestError;
use domain::content_proposal::{
    ContentProposal, ProposedChange, ProposedPermissions, ProposedTrust,
};
use gpui::{AppContext as _, Entity, TestAppContext};

fn requests(cx: &mut TestAppContext) -> Entity<LibraryRequests> {
    cx.new(|_| LibraryRequests::default())
}

fn content(id: &str, change: ProposedChange, at: &str) -> ContentProposal {
    ContentProposal {
        id: id.into(),
        target_id: None,
        base_etag: None,
        title: id.into(),
        actor: "agent:claude-code".into(),
        change,
        created_at: at.into(),
        updated_at: at.into(),
    }
}

fn source(id: &str, at: &str) -> ContentProposal {
    content(
        id,
        ProposedChange::Source(
            domain::upstream::ProposedSource::parse("https://github.com/acme/skills", None, None)
                .unwrap_or_else(|error| panic!("source: {error}")),
        ),
        at,
    )
}

fn trust(id: &str, at: &str) -> ContentProposal {
    content(
        id,
        ProposedChange::Trust(ProposedTrust {
            request: "{}".into(),
        }),
        at,
    )
}

fn tools(id: &str, resource: &str) -> ContentProposal {
    ContentProposal {
        target_id: Some(resource.into()),
        ..content(
            id,
            ProposedChange::Permissions(ProposedPermissions {
                requested: "---\nallowed-tools: Read\n---\n".into(),
                added: vec!["Read".into()],
            }),
            "2026-10-07T00:00:00Z",
        )
    }
}

fn ids<'a>(proposals: impl Iterator<Item = &'a ContentProposal>) -> Vec<String> {
    proposals.map(|proposal| proposal.id.clone()).collect()
}

/// Sources, trust requests and tools an agent asked for are kept, each findable where it shows.
#[gpui::test]
fn requests_are_findable_where_they_show(cx: &mut TestAppContext) {
    let requests = requests(cx);
    requests.update(cx, |requests, cx| {
        requests.receive_test_proposals(
            vec![
                trust("trust", "2026-10-07T00:00:02Z"),
                source("source", "2026-10-07T00:00:01Z"),
                tools("tools", "release-notes"),
            ],
            cx,
        );
    });
    requests.read_with(cx, |requests, _| {
        assert_eq!(ids(requests.sources()), ["source"]);
        assert_eq!(ids(requests.trust_requests()), ["trust"]);
        let release_notes = desktop_app::test_id("release-notes");
        assert_eq!(
            requests
                .permission_request(&release_notes)
                .map(|request| request.id.as_str()),
            Some("tools")
        );
        assert!(requests.wants_more_tools(&release_notes));
        assert!(!requests.wants_more_tools(&desktop_app::test_id("other")));
    });
}

/// Which rows want more tools follows every read of requests and of waiting permissions: a
/// read that no longer lists one clears its marker.
#[gpui::test]
fn wanting_more_tools_follows_each_read(cx: &mut TestAppContext) {
    let requests = requests(cx);
    let notes = desktop_app::test_id("release-notes");
    let tags = desktop_app::test_id("release-tags");
    let waiting =
        |id: &domain::identifiers::ResourceId| engine::install_preview::WaitingApprovals {
            resources: vec![engine::install_preview::WaitingResource {
                resource_id: id.clone(),
                name: id.to_string(),
                kind: domain::resource::ResourceKind::Skill,
                decisions: Vec::new(),
            }],
        };
    requests.update(cx, |requests, cx| {
        requests.receive_test_proposals(vec![tools("tools", "release-notes")], cx);
        requests.receive_test_waiting(waiting(&tags), cx);
        assert!(requests.wants_more_tools(&notes), "a request waits");
        assert!(requests.wants_more_tools(&tags), "its permissions wait");
        requests.receive_test_proposals(Vec::new(), cx);
        requests.receive_test_waiting(waiting(&notes), cx);
        assert!(
            requests.wants_more_tools(&notes),
            "now its permissions wait"
        );
        assert!(
            !requests.wants_more_tools(&tags),
            "nothing waits on it any more"
        );
    });
}

/// A source or trust request is announced once, when first seen; a re-read does not announce it
/// again, and tools an agent asked for are not announced (they show on the skill).
#[gpui::test]
fn a_request_is_announced_once(cx: &mut TestAppContext) {
    let requests = requests(cx);
    let arrived = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let seen = arrived.clone();
    let _subscription = cx.update(|cx| {
        cx.subscribe(&requests, move |_, RequestArrived(request), _| {
            seen.borrow_mut().push(request.id.clone());
        })
    });
    let all = vec![
        source("source", "2026-10-07T00:00:01Z"),
        tools("tools", "release-notes"),
    ];
    requests.update(cx, |requests, cx| {
        requests.receive_test_proposals(all.clone(), cx);
        requests.receive_test_proposals(all, cx);
        requests.receive_test_proposals(vec![trust("trust", "2026-10-07T00:00:02Z")], cx);
    });
    cx.run_until_parked();
    assert_eq!(*arrived.borrow(), ["source", "trust"]);
}

/// Saving runs beside other Library jobs, so the request read can find the Library's job
/// admission full. The read is tried again shortly rather than waiting for the next change.
#[gpui::test]
fn a_request_read_refused_while_the_library_is_busy_is_retried(cx: &mut TestAppContext) {
    let requests = requests(cx);
    // No change arrives while the test runs; the sender stays open.
    let (_wake, changes) = async_channel::bounded::<()>(1);
    let reads = std::rc::Rc::new(std::cell::Cell::new(0_usize));
    let counted = reads.clone();
    requests.update(cx, |requests, cx| {
        requests.watch_proposals(
            changes,
            move |_| {
                counted.set(counted.get() + 1);
                gpui::Task::ready(if counted.get() == 1 {
                    Err(SupervisorRequestError::Failed(
                        "library job admission is full at 3 jobs".to_owned(),
                    ))
                } else {
                    Ok(Proposals {
                        content: vec![source("source", "2026-10-07T00:00:00Z")],
                    })
                })
            },
            cx,
        );
    });
    cx.run_until_parked();
    assert_eq!(reads.get(), 1);
    assert!(requests.read_with(cx, |requests, _| requests.sources().next().is_none()));

    cx.executor()
        .advance_clock(std::time::Duration::from_secs(5));
    cx.run_until_parked();
    assert_eq!(reads.get(), 2, "the refused read is tried again");
    assert_eq!(
        requests.read_with(cx, |requests, _| ids(requests.sources())),
        ["source"]
    );
}

/// A read that keeps failing is tried a bounded number of times, then waits for the next
/// change.
#[gpui::test]
fn a_request_read_that_keeps_failing_stops_retrying(cx: &mut TestAppContext) {
    let requests = requests(cx);
    let (_wake, changes) = async_channel::bounded::<()>(1);
    let reads = std::rc::Rc::new(std::cell::Cell::new(0_usize));
    let counted = reads.clone();
    requests.update(cx, |requests, cx| {
        requests.watch_proposals(
            changes,
            move |_| {
                counted.set(counted.get() + 1);
                gpui::Task::ready(Err(SupervisorRequestError::Failed(
                    "library job admission is full at 3 jobs".to_owned(),
                )))
            },
            cx,
        );
    });
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(60));
    cx.run_until_parked();
    assert_eq!(reads.get(), 1 + super::PROPOSAL_READ_RETRIES as usize);
}
