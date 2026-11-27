use super::{ApprovalPlace, model_invocation_place, permissions_place};
use crate::supervisor::{ApplicationSupervisor, SupervisorHandle, tests::configure_for_test};
use domain::approval_link::ApprovalLink;
use domain::content_proposal::{ContentProposal, ProposedChange, ProposedPermissions};
use domain::identifiers::ResourceId;
use domain::resource::InvocationPolicy;
use domain::upstream::{ProposedSource, SourceUrl};
use engine::ids::LibraryId;
use gpui::TestAppContext;
use runtime::errors::SupervisorError;
use std::path::Path;
use tempfile::tempdir;

fn request(id: &str, target: Option<&str>, change: ProposedChange) -> ContentProposal {
    ContentProposal {
        id: id.to_owned(),
        target_id: target.map(str::to_owned),
        base_etag: None,
        title: "Review".to_owned(),
        actor: "agent:claude-code".to_owned(),
        change,
        created_at: "2026-11-23T10:00:00Z".to_owned(),
        updated_at: "2026-11-23T10:00:00Z".to_owned(),
    }
}

fn tools() -> ProposedChange {
    ProposedChange::Permissions(ProposedPermissions {
        requested: String::new(),
        added: vec!["Bash(git push:*)".to_owned()],
    })
}

/// A permissions link opens the details of the Resource the waiting request is about, where
/// its banner asks Allow or Don't allow.
#[test]
fn a_waiting_permission_request_opens_its_resource() {
    let requests = [
        request("proposal-other", Some("other"), tools()),
        request("proposal-1", Some("review"), tools()),
    ];
    assert_eq!(
        permissions_place("proposal-1", &requests),
        ApprovalPlace::Resource(crate::test_id("review"))
    );
}

/// An answered (so no longer stored), unknown, or other kind of request opens nothing: the app
/// says nothing waits.
#[test]
fn an_answered_or_unknown_request_waits_for_nothing() {
    let source = ProposedChange::Source(ProposedSource {
        url: SourceUrl::parse("https://github.com/acme/skills")
            .unwrap_or_else(|error| panic!("source url: {error}")),
        reference: None,
        path: None,
    });
    let requests = [
        request("proposal-1", Some("review"), tools()),
        request("proposal-source", None, source),
        request("proposal-untargeted", None, tools()),
        request("proposal-bad-target", Some("not a resource id"), tools()),
    ];
    for id in [
        "proposal-answered",
        "proposal-source",
        "proposal-untargeted",
        "proposal-bad-target",
    ] {
        assert_eq!(
            permissions_place(id, &requests),
            ApprovalPlace::NothingWaiting,
            "{id}"
        );
    }
    assert_eq!(
        permissions_place("proposal-1", &[]),
        ApprovalPlace::NothingWaiting
    );
}

/// A model-invocation link opens the skill while the model may not use it on its own; once
/// the user allowed it, or the skill is gone, nothing waits.
#[test]
fn model_invocation_waits_until_the_user_allows_it() {
    let review: ResourceId = crate::test_id("review");
    let off = InvocationPolicy::default();
    let on = InvocationPolicy {
        allow_model_invocation: true,
        ..InvocationPolicy::default()
    };
    assert_eq!(
        model_invocation_place(&review, Some(&off)),
        ApprovalPlace::Resource(review.clone())
    );
    assert_eq!(
        model_invocation_place(&review, Some(&on)),
        ApprovalPlace::NothingWaiting
    );
    assert_eq!(
        model_invocation_place(&review, None),
        ApprovalPlace::NothingWaiting
    );
}

fn create_skill(root: &Path, allow_model_invocation: bool) -> ResourceId {
    storage::authoring::ResourceAuthoring::default()
        .create_resource(
            root,
            domain::inputs::CreateResourceInput {
                name: format!("Review {allow_model_invocation}"),
                description: "Reviews code".into(),
                kind: domain::resource::ResourceKind::Skill,
                content: "# Review".into(),
                tags: Vec::new(),
                invocation_policy: InvocationPolicy {
                    allow_model_invocation,
                    ..InvocationPolicy::default()
                },
            },
        )
        .unwrap_or_else(|error| panic!("fixture resource: {error}"))
        .id
        .clone()
}

fn resolve(
    cx: &TestAppContext,
    handle: &SupervisorHandle,
    library: &LibraryId,
    link: ApprovalLink,
) -> ApprovalPlace {
    let task = cx.update(|app| handle.resolve_approval_link(library, link, app));
    cx.executor().allow_parking();
    cx.foreground_executor()
        .block_test(task)
        .unwrap_or_else(|error| panic!("resolve the link: {error}"))
}

/// Each kind of link resolves against the registered Library to where its decision is made,
/// and to "nothing waits" for an id that names nothing or was already decided.
#[gpui::test]
#[expect(
    clippy::needless_pass_by_ref_mut,
    reason = "gpui::test passes the context by mutable reference"
)]
fn links_resolve_against_the_registered_library(cx: &mut TestAppContext) {
    let root = tempdir().unwrap_or_else(|error| panic!("temporary library: {error}"));
    let waiting = create_skill(root.path(), false);
    let allowed = create_skill(root.path(), true);
    let request = storage::library_store::LibraryStore::open(root.path())
        .and_then(|mut store| {
            store.request_permissions(
                waiting.as_str(),
                "Review",
                "agent:claude-code",
                ProposedPermissions {
                    requested: "---\nname: review\nallowed-tools: Bash(git push:*)\n---\n# Review"
                        .to_owned(),
                    added: vec!["Bash(git push:*)".to_owned()],
                },
            )
        })
        .unwrap_or_else(|error| panic!("permission request: {error}"));
    let (handle, subscription) = cx
        .update(|app| {
            ApplicationSupervisor::install_for_test(app);
            let handle = app.global::<ApplicationSupervisor>().handle();
            configure_for_test(
                &mut handle.state.borrow_mut(),
                harnesses::configuration::HarnessConfiguration::new(true, std::iter::empty()),
            );
            let subscription = handle.register_library_blocking(app, root.path())?;
            Ok::<_, SupervisorError>((handle, subscription))
        })
        .unwrap_or_else(|error| panic!("library registration: {error}"));
    let library = subscription.library_id().clone();

    assert_eq!(
        resolve(cx, &handle, &library, ApprovalLink::Permissions(request.id)),
        ApprovalPlace::Resource(waiting.clone())
    );
    assert_eq!(
        resolve(
            cx,
            &handle,
            &library,
            ApprovalLink::Permissions("proposal-answered".to_owned())
        ),
        ApprovalPlace::NothingWaiting
    );
    assert_eq!(
        resolve(
            cx,
            &handle,
            &library,
            ApprovalLink::ModelInvocation(waiting.clone())
        ),
        ApprovalPlace::Resource(waiting)
    );
    assert_eq!(
        resolve(
            cx,
            &handle,
            &library,
            ApprovalLink::ModelInvocation(allowed)
        ),
        ApprovalPlace::NothingWaiting
    );
    assert_eq!(
        resolve(
            cx,
            &handle,
            &library,
            ApprovalLink::ModelInvocation(crate::test_id("gone"))
        ),
        ApprovalPlace::NothingWaiting
    );
    assert_eq!(
        resolve(cx, &handle, &library, ApprovalLink::EvalBudget),
        ApprovalPlace::AgentSettings
    );
    subscription.unregister();
}
