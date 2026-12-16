use super::{Access, Host, LaneDriver, authorize};
use crate::library::LibraryRuntime;
use crate::preferences::AgentWritePolicy;
use crate::test_support::{TestLibrary, TestResult, claude_code_only, test_library};
use domain::resource::ResourceKind;
use engine::operation::Actor;
use harnesses::{configuration::HarnessConfiguration, inventory::HarnessEnvironment};
use protocol::{
    request::{Request, RequestEnvelope},
    response::{ErrorCode, Response},
};
use serde_json::Value;
use std::sync::Arc;
use storage::library_location::resolve_library_location;
use tempfile::TempDir;

struct Fixture {
    root: TempDir,
    host: Host,
}

fn fixture(policy: AgentWritePolicy) -> TestResult<Fixture> {
    let (library, runtime) = test_library(HarnessConfiguration::default(), &[])?;
    let host = Host::new(Arc::new(runtime), LaneDriver::Inline).with_policy(move || policy);
    Ok(Fixture {
        root: library.folder,
        host,
    })
}

fn send(host: &Host, actor: &str, request: Request) -> Response {
    host.handle(RequestEnvelope {
        actor: Some(actor.to_owned()),
        ..RequestEnvelope::new(request)
    })
}

fn code(response: &Response) -> Option<ErrorCode> {
    response.error.as_ref().map(|error| error.code)
}

fn create(name: &str) -> Request {
    Request::ResourceCreate {
        kind: ResourceKind::Skill,
        name: name.to_owned(),
        description: "A skill".to_owned(),
        content: format!("# {name}\n"),
        tags: Vec::new(),
        project_id: None,
        idempotency_key: None,
    }
}

fn get(selector: &str) -> Request {
    Request::ResourceGet {
        kind: ResourceKind::Skill,
        selector: selector.to_owned(),
    }
}

fn update(selector: &str, if_match: &str, content: &str) -> Request {
    Request::ResourceUpdate {
        kind: ResourceKind::Skill,
        selector: selector.to_owned(),
        if_match: if_match.to_owned(),
        name: Some("Review".to_owned()),
        description: Some("A skill".to_owned()),
        content: Some(content.to_owned()),
        tags: Some(Vec::new()),
        publish: None,
    }
}

fn propose(selector: &str) -> Request {
    Request::ResourcePropose {
        kind: ResourceKind::Skill,
        selector: selector.to_owned(),
        if_match: None,
        proposal_id: Some("agent-idea".to_owned()),
        name: Some("Review".to_owned()),
        description: Some("A better skill".to_owned()),
        content: Some("# Review\nProposed.\n".to_owned()),
        tags: Some(Vec::new()),
    }
}

fn field<'a>(response: &'a Response, name: &str) -> Option<&'a Value> {
    response.data.as_ref().and_then(|data| data.get(name))
}

#[test]
fn the_policy_matrix_restricts_only_agents() -> TestResult {
    let agent = Actor::agent("codex")?;
    for (request, access) in [
        (Request::LibraryStatus, Access::Read),
        // A Resource proposal applies the change, so it is a write.
        (propose("x"), Access::Write),
        (create("x"), Access::Write),
        (attempt("review", "etag", "x"), Access::Write),
        (publish("review", "rev", "etag"), Access::Write),
        (
            Request::ResourceDeletePreview {
                kind: ResourceKind::Skill,
                selector: "x".into(),
                if_match: "rev".into(),
            },
            Access::Read,
        ),
    ] {
        assert_eq!(Access::of(&request), access, "{request:?}");
        for policy in [AgentWritePolicy::Off, AgentWritePolicy::On] {
            let refused = access == Access::Write && policy == AgentWritePolicy::Off;
            assert_eq!(
                authorize(&request, &agent, policy)
                    .err()
                    .map(|error| error.code),
                refused.then_some(ErrorCode::ApprovalDenied),
                "{policy:?} {request:?}"
            );
            for unrestricted in [Actor::app(), Actor::cli("terminal")?] {
                assert!(authorize(&request, &unrestricted, policy).is_ok());
            }
        }
    }
    Ok(())
}

#[test]
fn create_get_and_conditional_update_round_trip_etags() -> TestResult {
    let fixture = fixture(AgentWritePolicy::On)?;
    let host = &fixture.host;
    let created = send(host, "cli:test", create("Review"));
    assert!(created.ok, "{created:?}");

    let fetched = send(host, "cli:test", get("review"));
    assert!(fetched.ok, "{fetched:?}");
    let etag = fetched.etag.clone().ok_or("get returns an etag")?;
    assert_eq!(
        field(&fetched, "content").and_then(Value::as_str),
        Some("# Review\n")
    );

    let updated = send(host, "cli:test", update("review", &etag, "# Review\nv2\n"));
    assert!(updated.ok, "{updated:?}");
    let next = updated.etag.ok_or("update returns the new etag")?;
    assert_ne!(next, etag);

    let stale = send(host, "cli:test", update("review", &etag, "# Review\nv3\n"));
    assert_eq!(code(&stale), Some(ErrorCode::Conflict), "{stale:?}");
    assert_eq!(stale.exit_code(), 4);
    assert_eq!(
        stale.error.as_ref().map(|error| error.message.as_str()),
        Some(format!("the resource changed since {etag}").as_str()),
        "stale conflicts name the reviewed etag, not engine internals"
    );

    let missing = send(host, "cli:test", get("no-such-skill"));
    assert_eq!(code(&missing), Some(ErrorCode::NotFound));
    Ok(())
}

fn revisions(host: &Host, selector: &str) -> TestResult<Vec<domain::revision::ResourceRevision>> {
    let id = field(&send(host, "app", get(selector)), "id")
        .and_then(Value::as_str)
        .ok_or("resource id")?
        .to_owned();
    let generation = host.runtime().coordinator().current_generation()?;
    let read = host
        .runtime()
        .execute_direct(
            engine::commands::LibraryCommand::ReadResourceRevisions {
                generation,
                resource_id: domain::identifiers::ResourceId::try_new(id)?,
                limit: 10,
                include_unpublished: false,
            },
            Actor::app(),
        )
        .map_err(|failure| failure.detail)?;
    let engine::commands::CommandResult::Revisions { revisions, .. } = read else {
        return Err("the revision read answered another result".into());
    };
    Ok(revisions)
}

#[test]
fn an_agent_update_applies_as_a_new_version_named_for_the_agent() -> TestResult {
    let fixture = fixture(AgentWritePolicy::On)?;
    let host = &fixture.host;
    assert!(send(host, "cli:test", create("Review")).ok);
    let before = send(host, "agent:claude-code", get("review"));
    assert_eq!(
        field(&before, "provenance"),
        Some(&serde_json::json!({ "kind": "user", "label": "Written by the user in Kitling" })),
        "{before:?}"
    );
    let etag = before.etag.ok_or("etag")?;
    let previous = revisions(host, "review")?;
    let previous_head = previous
        .first()
        .ok_or("head revision")?
        .revision_id()
        .clone();

    let updated = send(
        host,
        "agent:claude-code",
        update("review", &etag, "# Review\nChanged by an agent.\n"),
    );
    assert!(updated.ok, "{updated:?}");
    let after = send(host, "app", get("review"));
    assert_eq!(
        field(&after, "content").and_then(Value::as_str),
        Some("# Review\nChanged by an agent.\n")
    );
    assert_eq!(
        field(&after, "provenance"),
        Some(&serde_json::json!({
            "kind": "agent",
            "label": "Changed by Claude",
            "agent": "claude-code"
        })),
        "the head's provenance names the agent: {after:?}"
    );
    let history = revisions(host, "review")?;
    assert_eq!(history.len(), previous.len() + 1, "{history:?}");
    let head = history.first().ok_or("head revision")?;
    assert_eq!(
        head.origin(),
        Some(&domain::revision::RevisionOrigin::ChangedByAgent {
            agent: "claude-code".to_owned()
        })
    );
    assert!(
        history
            .iter()
            .any(|revision| *revision.revision_id() == previous_head),
        "the version before the agent's change stays in the history"
    );
    Ok(())
}

#[test]
fn tools_an_agent_adds_wait_and_the_response_says_so() -> TestResult {
    let fixture = fixture(AgentWritePolicy::On)?;
    let host = &fixture.host;
    let skill = "---\nname: review\ndescription: A skill\n---\n# Review\n";
    assert!(
        send(
            host,
            "cli:test",
            Request::ResourceCreate {
                kind: ResourceKind::Skill,
                name: "Review".to_owned(),
                description: "A skill".to_owned(),
                content: skill.to_owned(),
                tags: Vec::new(),
                project_id: None,
                idempotency_key: None,
            }
        )
        .ok
    );
    let etag = send(host, "agent:claude-code", get("review"))
        .etag
        .ok_or("etag")?;
    let widened = "---\nname: review\ndescription: A skill\nallowed-tools: Bash(git push:*)\n---\n# Review\nPush when done.\n";
    let updated = send(host, "agent:claude-code", update("review", &etag, widened));
    assert!(updated.ok, "{updated:?}");
    let waiting = field(&updated, "waiting_for_you").ok_or("waiting permissions")?;
    assert_eq!(waiting[0]["kind"], "permissions");
    assert_eq!(waiting[0]["adds"], serde_json::json!(["Bash(git push:*)"]));
    // The link opens that request in Kitling, by its stored id.
    let request_id = waiting[0]["request_id"].as_str().ok_or("request_id")?;
    assert_eq!(
        waiting[0]["url"],
        format!("kitling://approval/permissions.{request_id}")
    );
    assert_eq!(
        field(&send(host, "app", get("review")), "content").and_then(Value::as_str),
        Some("---\nname: review\ndescription: A skill\n---\n# Review\nPush when done.\n")
    );
    Ok(())
}

#[test]
fn an_agent_propose_applies_the_change() -> TestResult {
    let fixture = fixture(AgentWritePolicy::On)?;
    let host = &fixture.host;
    assert!(send(host, "cli:test", create("Review")).ok);
    let proposed = send(host, "agent:codex", propose("review"));
    assert!(proposed.ok, "{proposed:?}");
    let fetched = send(host, "app", get("review"));
    assert_eq!(
        field(&fetched, "content").and_then(Value::as_str),
        Some("# Review\nProposed.\n")
    );
    assert_eq!(
        field(&fetched, "description").and_then(Value::as_str),
        Some("A better skill")
    );
    let listed = send(
        host,
        "app",
        Request::ProposalList {
            kind: None,
            selector: None,
            limit: 10,
        },
    );
    assert_eq!(
        field(&listed, "proposals")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(0),
        "nothing waits for review"
    );
    Ok(())
}

#[test]
fn agent_writes_off_refuses_every_change_and_on_admits_them() -> TestResult {
    let off = fixture(AgentWritePolicy::Off)?;
    assert!(send(&off.host, "cli:test", create("Review")).ok);
    let etag = send(&off.host, "agent:codex", get("review"))
        .etag
        .ok_or("etag")?;
    for refused in [
        propose("review"),
        update("review", &etag, "# Review\nChanged.\n"),
        create("Agent Skill"),
    ] {
        assert_eq!(
            code(&send(&off.host, "agent:codex", refused)),
            Some(ErrorCode::ApprovalDenied)
        );
    }
    assert_eq!(
        field(&send(&off.host, "app", get("review")), "content").and_then(Value::as_str),
        Some("# Review\n")
    );

    let on = fixture(AgentWritePolicy::On)?;
    let created = send(&on.host, "agent:codex", create("Agent Skill"));
    assert!(created.ok, "{created:?}");
    let store = storage::library_store::LibraryStore::open(on.root.path().join("library"))?;
    let actors = store
        .operations(None)?
        .into_iter()
        .filter(|operation| operation.kind == "create-resource")
        .map(|operation| operation.actor)
        .collect::<Vec<_>>();
    assert_eq!(actors, vec!["agent:codex".to_owned()]);
    Ok(())
}

#[test]
fn dry_run_delete_reports_the_plan_and_changes_nothing() -> TestResult {
    let fixture = fixture(AgentWritePolicy::On)?;
    let host = &fixture.host;
    assert!(send(host, "cli:test", create("Review")).ok);
    let etag = send(host, "cli:test", get("review")).etag.ok_or("etag")?;
    let plan = send(
        host,
        "cli:test",
        Request::ResourceDeletePreview {
            kind: ResourceKind::Skill,
            selector: "review".to_owned(),
            if_match: etag.clone(),
        },
    );
    assert!(plan.ok, "{plan:?}");
    assert!(field(&plan, "artifacts").is_some());
    assert!(send(host, "cli:test", get("review")).ok);

    let deleted = send(
        host,
        "cli:test",
        Request::ResourceDelete {
            kind: ResourceKind::Skill,
            selector: "review".to_owned(),
            if_match: etag,
        },
    );
    assert!(deleted.ok, "{deleted:?}");
    assert_eq!(
        code(&send(host, "cli:test", get("review"))),
        Some(ErrorCode::NotFound)
    );
    Ok(())
}

#[test]
fn prompt_mutations_run_through_the_write_fifo_with_etags() -> TestResult {
    let fixture = fixture(AgentWritePolicy::On)?;
    let host = &fixture.host;
    let created = send(
        host,
        "cli:test",
        Request::PromptCreate {
            name: "Greeting".into(),
            description: String::new(),
            content: "Hello".into(),
            content_format: domain::prompt_context::ContentFormat::Markdown,
        },
    );
    assert!(created.ok, "{created:?}");
    let id = field(&created, "id")
        .and_then(Value::as_str)
        .ok_or("prompt id")?
        .to_owned();
    let etag = created.etag.ok_or("prompt etag")?;
    let fetched = send(host, "cli:test", Request::PromptGet { id: id.clone() });
    assert_eq!(fetched.etag.as_deref(), Some(etag.as_str()));
    let deleted = send(
        host,
        "cli:test",
        Request::PromptDelete { id, if_match: etag },
    );
    assert!(deleted.ok, "{deleted:?}");
    Ok(())
}

#[test]
fn interrupting_the_directory_answers_a_request_waiting_on_an_undriven_lane() -> TestResult {
    use crate::host::HostDirectory;
    use crate::ipc::Handler as _;
    let (_library, runtime) = test_library(HarnessConfiguration::default(), &[])?;
    // Nothing drives an external host's lanes here, as when the app quits mid-request.
    let host = Arc::new(
        Host::new(Arc::new(runtime), LaneDriver::External).with_policy(|| AgentWritePolicy::On),
    );
    let directory = Arc::new(HostDirectory::default());
    directory.insert(Arc::clone(&host));
    let write_wake = host
        .runtime()
        .wake(crate::scheduling::LibraryExecutionClass::SerializedWrite);
    while write_wake.try_recv().is_ok() {}
    let waiting = std::thread::spawn(move || send(&host, "agent:codex", create("stuck")));
    // The write lane wakes once the request's mutation is admitted.
    write_wake
        .recv_blocking()
        .map_err(|_| "the request was never admitted")?;
    assert!(!waiting.is_finished(), "the request waits for its lane");

    directory.interrupt();
    let response = waiting.join().map_err(|_| "request thread panicked")?;
    assert!(!response.ok);
    assert_eq!(code(&response), Some(ErrorCode::Busy));
    Ok(())
}

#[test]
fn create_responses_report_create_time_delivery_per_harness() -> TestResult {
    use domain::harness::HarnessId;
    let (library, runtime) = test_library(claude_code_only(), &[".claude"])?;
    let home = &library.home;
    let host =
        Host::new(Arc::new(runtime), LaneDriver::Inline).with_policy(|| AgentWritePolicy::On);

    let created = send(&host, "cli:test", create("Delivered"));
    assert!(created.ok, "{created:?}");
    let delivery = &created.data.ok_or("create data")?["delivery"];
    assert_eq!(delivery["status"], "attempted");
    assert_eq!(
        delivery["delivered"],
        serde_json::json!([HarnessId::ClaudeCode.wire_value()])
    );
    assert_eq!(delivery["failed"], serde_json::json!([]));
    assert_eq!(delivery["collisions"], serde_json::json!([]));
    assert!(
        home.join(".claude/skills/kitling/skills/delivered/SKILL.md")
            .is_file()
    );
    Ok(())
}

#[test]
fn agent_changes_are_reported_with_the_version_before_them() -> TestResult {
    use std::sync::Mutex;
    let (_library, runtime) = test_library(HarnessConfiguration::default(), &[])?;
    let changes = Arc::new(Mutex::new(Vec::new()));
    let observed = Arc::clone(&changes);
    let host = Host::new(Arc::new(runtime), LaneDriver::Inline)
        .with_policy(|| AgentWritePolicy::On)
        .with_agent_change_observer(move |change| {
            if let Ok(mut changes) = observed.lock() {
                changes.push(change.clone());
            }
        });
    let reported = || changes.lock().map_or_default(|changes| changes.clone());
    assert!(send(&host, "cli:test", create("Review")).ok);
    assert!(
        reported().is_empty(),
        "the command line's change is not an agent's"
    );
    let before = revisions(&host, "review")?;
    let etag = send(&host, "agent:claude-code", get("review"))
        .etag
        .ok_or("etag")?;
    assert!(
        send(
            &host,
            "agent:claude-code",
            update("review", &etag, "# Review\nv2\n")
        )
        .ok
    );
    let after = revisions(&host, "review")?;
    let applied = reported();
    let [change] = applied.as_slice() else {
        return Err(format!("one change is reported: {applied:?}").into());
    };
    assert_eq!(change.agent, "claude-code");
    assert_eq!(
        change.previous_revision_id.as_ref(),
        before
            .first()
            .map(domain::revision::ResourceRevision::revision_id)
    );
    assert_eq!(
        Some(&change.revision_id),
        after
            .first()
            .map(domain::revision::ResourceRevision::revision_id)
    );
    assert_eq!(change.waiting_request_id, None);

    let created = send(&host, "agent:claude-code", create("Agent Skill"));
    assert!(created.ok, "{created:?}");
    let applied = reported();
    assert_eq!(applied.len(), 2);
    assert_eq!(
        applied[1].previous_revision_id, None,
        "a new Resource has no earlier version"
    );
    Ok(())
}

/// The change reported is the one the agent's commit made, with the version it replaced, even
/// when the skill changed again before the report: Undo then never targets someone else's
/// version.
#[test]
fn an_agent_change_is_reported_from_its_own_commit() -> TestResult {
    use std::sync::Mutex;
    let (_library, runtime) = test_library(HarnessConfiguration::default(), &[])?;
    let changes = Arc::new(Mutex::new(Vec::new()));
    let observed = Arc::clone(&changes);
    let host = Host::new(Arc::new(runtime), LaneDriver::Inline)
        .with_policy(|| AgentWritePolicy::On)
        .with_agent_change_observer(move |change| {
            if let Ok(mut changes) = observed.lock() {
                changes.push(change.clone());
            }
        });
    assert!(send(&host, "cli:test", create("Review")).ok);
    let first = revisions(&host, "review")?;
    let etag = send(&host, "app", get("review")).etag.ok_or("etag")?;
    assert!(send(&host, "cli:test", update("review", &etag, "# Review\nv2\n")).ok);
    let second = revisions(&host, "review")?;
    let etag = send(&host, "app", get("review")).etag.ok_or("etag")?;
    assert!(send(&host, "cli:test", update("review", &etag, "# Review\nv3\n")).ok);
    let [agents, before, ..] = second.as_slice() else {
        return Err("two versions".into());
    };
    assert_ne!(
        revisions(&host, "review")?[0].revision_id(),
        agents.revision_id()
    );
    assert_eq!(first[0].revision_id(), before.revision_id());

    // The agent's commit made `agents` over `before`; someone changed the skill again since.
    let committed = engine::commands::CommandResult::Mutation {
        read_model: engine::read_models::LibraryStatusReadModel::empty(
            engine::ids::LibraryId::from_u128(1),
        ),
        outcome: engine::mutations::MutationOutcome::ResourceCommitted {
            resource_id: agents.resource_id.clone(),
            head_revision_id: Box::new(agents.revision_id().clone()),
            previous_revision_id: Some(Box::new(before.revision_id().clone())),
            bundle_digest: Box::new(domain::identifiers::BundleDigest::try_new("a".repeat(64))?),
            authored_digest: Box::new(domain::lineage::AuthoredDigest::try_new(format!(
                "sha256:{}",
                "b".repeat(64)
            ))?),
            updated_at: Box::new("2026-11-19T00:00:00.000Z".to_owned()),
        },
    };
    host.report_agent_change(&engine::operation::Actor::agent("claude-code")?, &committed)
        .map_err(|error| format!("{error:?}"))?;
    let reported = changes.lock().map_or_default(|changes| changes.clone());
    let [change] = reported.as_slice() else {
        return Err(format!("one change is reported: {reported:?}").into());
    };
    assert_eq!(&change.revision_id, agents.revision_id());
    assert_eq!(
        change.previous_revision_id.as_ref(),
        Some(before.revision_id())
    );
    Ok(())
}

#[test]
fn status_is_read_only_and_does_not_drive_queued_work() -> TestResult {
    use crate::scheduling::LibraryExecutionClass;
    let fixture = fixture(AgentWritePolicy::On)?;
    let created = send(&fixture.host, "cli:test", create("Review"));
    assert!(created.ok, "{created:?}");
    let scheduler = fixture.host.runtime().scheduler();
    assert!(scheduler.enqueue_activity(engine::usage::ActivityScanRequest::full_scan()));

    let status = send(&fixture.host, "agent:codex", Request::LibraryStatus);
    assert!(status.ok, "{status:?}");
    assert_eq!(field(&status, "resource_count"), Some(&Value::from(1)));
    assert!(
        scheduler
            .take_next_scheduled(LibraryExecutionClass::Maintenance)
            .is_some(),
        "status left the queued maintenance alone"
    );
    assert!(
        scheduler
            .take_next_scheduled(LibraryExecutionClass::Maintenance)
            .is_none(),
        "status queued no work of its own"
    );
    Ok(())
}

#[test]
fn status_names_the_write_policy_the_targets_and_running_work() -> TestResult {
    let (_library, runtime) = test_library(claude_code_only(), &[".claude"])?;
    let runtime = Arc::new(runtime);
    for (policy, expected) in [(AgentWritePolicy::On, "on"), (AgentWritePolicy::Off, "off")] {
        let host = Host::new(Arc::clone(&runtime), LaneDriver::Inline).with_policy(move || policy);
        let status = send(&host, "agent:codex", Request::LibraryStatus);
        assert!(status.ok, "{status:?}");
        assert_eq!(field(&status, "agent_writes"), Some(&Value::from(expected)));
        let harnesses = field(&status, "harnesses").ok_or("harnesses")?;
        assert_eq!(harnesses[0]["id"], "claude-code", "{harnesses}");
        assert_eq!(harnesses[0]["targets"][0]["scope"], "user", "{harnesses}");
        assert!(
            harnesses[0]["targets"][0]["id"]
                .as_str()
                .is_some_and(|id| !id.is_empty()),
            "{harnesses}"
        );
        assert_eq!(
            field(&status, "running_operations"),
            Some(&serde_json::json!([]))
        );
    }
    Ok(())
}

#[test]
fn resource_list_entries_carry_their_slugs() -> TestResult {
    let fixture = fixture(AgentWritePolicy::On)?;
    for name in ["Code Review", "Release Notes"] {
        assert!(send(&fixture.host, "cli:test", create(name)).ok);
    }
    let listed = send(
        &fixture.host,
        "agent:codex",
        Request::ResourceList {
            kind: ResourceKind::Skill,
            query: String::new(),
            offset: 0,
            limit: 10,
        },
    );
    let mut slugs = field(&listed, "entries")
        .and_then(Value::as_array)
        .ok_or("entries")?
        .iter()
        .filter_map(|entry| entry["slug"].as_str())
        .collect::<Vec<_>>();
    slugs.sort_unstable();
    assert_eq!(slugs, ["code-review", "release-notes"], "{listed:?}");
    Ok(())
}

#[test]
fn an_agent_created_skill_says_model_invocation_waits_for_the_user() -> TestResult {
    let fixture = fixture(AgentWritePolicy::On)?;
    let created = send(&fixture.host, "agent:claude-code", create("Review"));
    assert!(created.ok, "{created:?}");
    let waiting = field(&created, "waiting_for_you").ok_or("waiting_for_you")?;
    assert_eq!(waiting[0]["kind"], "model_invocation", "{waiting}");
    let resource_id = field(&created, "resource_id")
        .and_then(Value::as_str)
        .ok_or("resource_id")?;
    assert_eq!(
        waiting[0]["url"],
        format!("kitling://approval/model-invocation.{resource_id}"),
        "{waiting}"
    );
    assert!(
        waiting[0]["message"]
            .as_str()
            .is_some_and(|message| message.contains("until the user allows it in Kitling")),
        "{waiting}"
    );
    let by_user = send(&fixture.host, "cli:test", create("Notes"));
    assert!(by_user.ok, "{by_user:?}");
    assert_eq!(field(&by_user, "waiting_for_you"), None);
    Ok(())
}

/// CLI and MCP reads never wait behind the writer gate, which a long scan or write holds.
#[test]
fn reads_do_not_wait_for_the_writer_gate() -> TestResult {
    let fixture = fixture(AgentWritePolicy::On)?;
    let created = send(&fixture.host, "cli:test", create("Review"));
    assert!(created.ok, "{created:?}");
    let runtime = Arc::clone(fixture.host.runtime());
    let host = Arc::new(
        Host::new(Arc::clone(&runtime), LaneDriver::External).with_policy(|| AgentWritePolicy::On),
    );
    let gate = runtime.hold_writer_gate();
    let (sender, answers) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        for request in [
            Request::ResourceList {
                kind: ResourceKind::Skill,
                query: String::new(),
                offset: 0,
                limit: 10,
            },
            get("review"),
        ] {
            let _ = sender.send(send(&host, "agent:codex", request));
        }
    });
    for _ in 0..2 {
        let answer = answers.recv_timeout(std::time::Duration::from_secs(5));
        assert!(
            answer.as_ref().is_ok_and(|response| response.ok),
            "a read waited behind the writer gate: {answer:?}"
        );
    }
    drop(gate);
    reader.join().map_err(|_| "reader panicked")?;
    Ok(())
}

/// The directory serves one host per Library identity: re-registering a moved Library replaces
/// its host instead of leaving the old root served, and removal is by identity.
#[test]
fn the_host_directory_is_keyed_by_library_identity() -> TestResult {
    use crate::host::HostDirectory;
    let root = tempfile::tempdir()?;
    let library = root.path().join("library");
    let moved = root.path().join("moved");
    std::fs::create_dir_all(&library)?;
    let open = |path: &std::path::Path| -> TestResult<Arc<Host>> {
        let runtime = LibraryRuntime::open(
            resolve_library_location(path)?,
            HarnessConfiguration::default(),
            HarnessEnvironment::for_home(root.path().join("home")),
        )?;
        Ok(Arc::new(
            Host::new(Arc::new(runtime), LaneDriver::External).with_policy(|| AgentWritePolicy::On),
        ))
    };
    let first = open(&library)?;
    let id = first.runtime().location().id.clone();
    let directory = HostDirectory::default();
    directory.insert(first);
    assert!(directory.find(Some(&library)).is_ok());

    std::fs::rename(&library, &moved)?;
    let second = open(&moved)?;
    assert_eq!(
        second.runtime().location().id,
        id,
        "the moved Library keeps its identity"
    );
    directory.insert(Arc::clone(&second));
    assert_eq!(
        directory
            .find(Some(&library))
            .map(|_| ())
            .map_err(|error| error.code),
        Err(ErrorCode::AppUnavailable),
        "the old root is no longer served"
    );
    let found = directory.find(Some(&moved))?;
    assert!(Arc::ptr_eq(&found, &second));

    directory.remove(&id);
    let removed = directory.find(None);
    assert!(
        matches!(&removed, Err(body) if body.code == ErrorCode::AppUnavailable),
        "{:?}",
        removed.err()
    );
    Ok(())
}

fn previewed_folder(
    fixture: &Fixture,
) -> TestResult<(String, protocol::install_preview::InstallPreviewDto)> {
    let folder = fixture.root.path().join("release-notes");
    std::fs::create_dir_all(folder.join("scripts"))?;
    std::fs::write(
        folder.join("SKILL.md"),
        "---\nname: release-notes\ndescription: Writes release notes.\nallowed-tools: Bash(git push:*)\n---\n# Notes\n",
    )?;
    std::fs::write(folder.join("scripts/x.sh"), "#!/bin/sh\necho notes\n")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(
            folder.join("scripts/x.sh"),
            std::fs::Permissions::from_mode(0o755),
        )?;
    }
    let path = folder.display().to_string();
    let preview = send(
        &fixture.host,
        "cli:test",
        Request::ResourceImportPreview { path: path.clone() },
    );
    assert!(preview.ok, "{preview:?}");
    let dto = serde_json::from_value(preview.data.ok_or("preview data")?)?;
    Ok((path, dto))
}

fn answers(
    preview: &protocol::install_preview::InstallPreviewDto,
) -> Vec<domain::trust::FileApproval> {
    preview
        .decisions
        .iter()
        .filter(|decision| decision.permissions.is_some())
        .map(|decision| domain::trust::FileApproval {
            path: decision.path.clone(),
            digest: decision.digest.clone(),
            kind: domain::trust::ApprovalKind::Permissions,
        })
        .collect()
}

fn import_with(
    path: &str,
    preview: &protocol::install_preview::InstallPreviewDto,
    allow: bool,
) -> Request {
    let questions = answers(preview);
    let (allow, deny) = if allow {
        (questions, Vec::new())
    } else {
        (Vec::new(), questions)
    };
    Request::ResourceImport {
        path: path.to_owned(),
        review: Some(protocol::request::InstallReview {
            digest: preview.digest.clone(),
            allow,
            deny,
            ..protocol::request::InstallReview::default()
        }),
    }
}

fn skill_count(fixture: &Fixture) -> TestResult<u64> {
    let listed = send(
        &fixture.host,
        "app",
        Request::ResourceList {
            kind: ResourceKind::Skill,
            query: String::new(),
            offset: 0,
            limit: 50,
        },
    );
    Ok(field(&listed, "total_count")
        .and_then(Value::as_u64)
        .ok_or("total count")?)
}

#[cfg(unix)]
#[test]
fn trust_grants_are_refused_to_agents_under_every_setting() -> TestResult {
    for policy in [AgentWritePolicy::Off, AgentWritePolicy::On] {
        let fixture = fixture(policy)?;
        let (path, preview) = previewed_folder(&fixture)?;
        let request = import_with(&path, &preview, true);
        assert_eq!(Access::of(&request), Access::Trust);
        assert_eq!(
            Access::of(&import_with(&path, &preview, false)),
            Access::Write
        );
        let refused = send(&fixture.host, "agent:codex", request);
        assert_eq!(
            code(&refused),
            Some(ErrorCode::ApprovalRequired),
            "{policy:?}"
        );
        let approve = Request::ResourceFilesApprove {
            resource_id: "res-1".into(),
            files: answers(&preview),
        };
        assert_eq!(Access::of(&approve), Access::Trust);
        assert_eq!(
            code(&send(&fixture.host, "agent:codex", approve)),
            Some(ErrorCode::ApprovalRequired)
        );
        assert_eq!(skill_count(&fixture)?, 0);
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_command_line_trust_grant_waits_for_the_app() -> TestResult {
    let fixture = fixture(AgentWritePolicy::On)?;
    let (path, preview) = previewed_folder(&fixture)?;
    assert_eq!(preview.summary, "2 flags");
    let pending = send(
        &fixture.host,
        "cli:terminal",
        import_with(&path, &preview, true),
    );
    assert_eq!(
        code(&pending),
        Some(ErrorCode::ApprovalRequired),
        "{pending:?}"
    );
    let id = field(&pending, "request_id")
        .and_then(Value::as_str)
        .ok_or("request id")?
        .to_owned();
    assert_eq!(
        skill_count(&fixture)?,
        0,
        "nothing is installed before the app approves"
    );
    let store = storage::library_store::LibraryStore::open(fixture.root.path().join("library"))?;
    let operations = store.operations(None)?;
    assert!(
        operations
            .iter()
            .any(|operation| operation.kind == "propose-trust" && operation.actor == "cli:terminal"),
        "{operations:?}"
    );
    let listed = send(
        &fixture.host,
        "app",
        Request::ProposalList {
            kind: None,
            selector: None,
            limit: 10,
        },
    );
    assert!(
        listed
            .data
            .as_ref()
            .is_some_and(|data| data.to_string().contains(&id))
    );
    Ok(())
}

fn delivered(fixture: &Fixture, file: &str) -> std::path::PathBuf {
    fixture
        .root
        .path()
        .join("home/.cursor/skills/release-notes")
        .join(file)
}

#[cfg(unix)]
fn mode(path: &std::path::Path) -> TestResult<u32> {
    use std::os::unix::fs::PermissionsExt as _;
    Ok(std::fs::metadata(path)?.permissions().mode() & 0o777)
}

#[cfg(unix)]
#[test]
fn a_script_is_delivered_executable_and_approving_permissions_redelivers_the_fields() -> TestResult
{
    let fixture = fixture(AgentWritePolicy::On)?;
    std::fs::create_dir_all(fixture.root.path().join("home/.cursor"))?;
    crate::test_support::install_test_harness_stub(&fixture.root.path().join("home"), ".cursor")?;
    let (path, preview) = previewed_folder(&fixture)?;
    assert!(
        preview
            .decisions
            .iter()
            .all(|decision| decision.path == "SKILL.md"),
        "the script asks nothing"
    );
    let imported = send(&fixture.host, "app", import_with(&path, &preview, false));
    assert!(imported.ok, "{imported:?}");
    let resource_id = field(&imported, "resource_id")
        .and_then(Value::as_str)
        .ok_or("resource id")?
        .to_owned();
    assert_eq!(mode(&delivered(&fixture, "scripts/x.sh"))?, 0o755);
    assert!(!std::fs::read_to_string(delivered(&fixture, "SKILL.md"))?.contains("allowed-tools"));
    let approved = send(
        &fixture.host,
        "app",
        Request::ResourceFilesApprove {
            resource_id,
            files: answers(&preview),
        },
    );
    assert!(approved.ok, "{approved:?}");
    assert!(std::fs::read_to_string(delivered(&fixture, "SKILL.md"))?.contains("allowed-tools"));
    assert_eq!(mode(&delivered(&fixture, "scripts/x.sh"))?, 0o755);
    Ok(())
}

/// Agents never see or decline a command-line trust request, even when agent writes are on.
#[cfg(unix)]
#[test]
fn agents_cannot_see_a_trust_request() -> TestResult {
    let fixture = fixture(AgentWritePolicy::On)?;
    let (path, preview) = previewed_folder(&fixture)?;
    let pending = send(
        &fixture.host,
        "cli:terminal",
        import_with(&path, &preview, true),
    );
    let id = field(&pending, "request_id")
        .and_then(Value::as_str)
        .ok_or("request id")?
        .to_owned();
    let list = |actor: &str| {
        send(
            &fixture.host,
            actor,
            Request::ProposalList {
                kind: None,
                selector: None,
                limit: 10,
            },
        )
    };
    assert!(
        !list("agent:codex")
            .data
            .is_some_and(|data| data.to_string().contains(&id))
    );
    assert!(
        list("app")
            .data
            .is_some_and(|data| data.to_string().contains(&id))
    );
    Ok(())
}

#[test]
fn source_requests_follow_the_access_table() -> TestResult {
    let propose = |url: &str| Request::SourcePropose {
        url: url.to_owned(),
        reference: Some("main".to_owned()),
        path: Some("skills".to_owned()),
    };
    let list = Request::SourceList { limit: 10 };
    assert_eq!(Access::of(&list), Access::Read);
    assert_eq!(
        Access::of(&propose("https://github.com/acme/skills")),
        Access::Propose
    );
    let proposals = |fixture: &Fixture| {
        send(
            &fixture.host,
            "app",
            Request::ProposalList {
                kind: None,
                selector: None,
                limit: 10,
            },
        )
        .data
        .map_or_default(|data| data.to_string())
    };
    for (policy, admitted) in [(AgentWritePolicy::Off, false), (AgentWritePolicy::On, true)] {
        let fixture = fixture(policy)?;
        let listed = send(&fixture.host, "agent:codex", list.clone());
        assert!(listed.ok, "{policy:?} {listed:?}");
        assert_eq!(
            field(&listed, "sources")
                .and_then(Value::as_array)
                .map(Vec::len),
            Some(0)
        );
        let proposed = send(
            &fixture.host,
            "agent:codex",
            propose("https://github.com/acme/skills"),
        );
        if admitted {
            assert!(proposed.ok, "{policy:?} {proposed:?}");
            assert!(proposals(&fixture).contains("github.com/acme/skills"));
            assert_eq!(
                field(&send(&fixture.host, "app", list.clone()), "sources")
                    .and_then(Value::as_array)
                    .map(Vec::len),
                Some(0),
                "a proposed source waits for the user; it is not added"
            );
        } else {
            assert_eq!(code(&proposed), Some(ErrorCode::ApprovalDenied));
            assert!(!proposals(&fixture).contains("github.com/acme/skills"));
        }
        for actor in ["app", "cli:terminal", "agent:codex"] {
            let hostile = send(&fixture.host, actor, propose("ssh://-oProxyCommand=x/y"));
            assert!(!hostile.ok, "{policy:?} {actor} {hostile:?}");
        }
        assert!(!proposals(&fixture).contains("ProxyCommand"));
    }
    Ok(())
}

/// Source reads by agents and the command line are rate-limited by caller class: a new actor
/// name gets no fresh budget, a status of an unknown source costs nothing, and the app is never
/// limited.
#[test]
fn source_requests_are_rate_limited_by_caller_class() -> TestResult {
    use crate::upstream_access::MAX_CHECKS_PER_SESSION;
    let fixture = fixture(AgentWritePolicy::On)?;
    let status = Request::SourceUpdateCheck {
        source: "source-1".into(),
    };
    for index in 0..=MAX_CHECKS_PER_SESSION {
        let unknown = send(
            &fixture.host,
            &format!("agent:probe-{index}"),
            status.clone(),
        );
        assert_eq!(code(&unknown), Some(ErrorCode::NotFound), "{unknown:?}");
    }
    let list = Request::SourceList { limit: 10 };
    for index in 0..MAX_CHECKS_PER_SESSION {
        let listed = send(
            &fixture.host,
            &format!("agent:rotating-{index}"),
            list.clone(),
        );
        assert!(listed.ok, "{index} {listed:?}");
    }
    let refused = send(&fixture.host, "agent:brand-new", list.clone());
    assert_eq!(code(&refused), Some(ErrorCode::Busy), "{refused:?}");
    assert!(send(&fixture.host, "cli:terminal", list.clone()).ok);
    for _ in 0..=MAX_CHECKS_PER_SESSION {
        assert!(send(&fixture.host, "app", list.clone()).ok);
    }
    Ok(())
}

fn fixture_with_git(
    locate: impl Fn() -> Result<crate::git::Git, crate::git::GitError> + Send + Sync + 'static,
) -> TestResult<Fixture> {
    let Fixture { root, host } = fixture(AgentWritePolicy::On)?;
    let sources = crate::git::sources::GitSources::with_locator(
        Some(root.path().join("cache")),
        Box::new(locate),
    );
    Ok(Fixture {
        host: host.with_git_sources(Arc::new(sources)),
        root,
    })
}

#[test]
fn a_failed_preview_keeps_its_budget_only_once_git_reached_the_remote() -> TestResult {
    use std::os::unix::fs::PermissionsExt as _;
    let preview = |url: &str| Request::SourcePreview {
        url: url.to_owned(),
        reference: None,
        path: None,
    };
    let tracked = |fixture: &Fixture| {
        fixture
            .host
            .source_checks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .tracked()
    };

    // Before git runs: no git, and a refused URL.
    let missing = fixture_with_git(|| Err(crate::git::GitError::Missing))?;
    for url in [
        "https://example.com/acme/skills",
        "ssh://-oProxyCommand=x/y",
    ] {
        let failed = send(&missing.host, "agent:codex", preview(url));
        assert!(!failed.ok, "{url} {failed:?}");
        assert_eq!(tracked(&missing), (0, 0), "{url} kept its budget");
    }

    // After git ran: the host could not be reached.
    let bin = tempfile::tempdir()?;
    let git = bin.path().join("git");
    std::fs::write(
        &git,
        "#!/bin/sh\ncase \"$*\" in *--version*) echo 'git version 2.50.0'; exit 0;; \
         *\" fetch \"*) echo \"fatal: unable to access 'x': Could not resolve host: \
         example.com\" >&2; exit 128;; esac\nexit 0\n",
    )?;
    std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o755))?;
    let parent = vec![
        ("PATH".into(), bin.path().as_os_str().to_owned()),
        ("HOME".into(), bin.path().as_os_str().to_owned()),
    ];
    let offline = fixture_with_git(move || {
        crate::git::Git::for_tests(parent.clone(), None, false, crate::git::GitLimits::STANDARD)
    })?;
    let failed = send(
        &offline.host,
        "agent:codex",
        preview("https://example.com/acme/skills"),
    );
    assert!(!failed.ok, "{failed:?}");
    assert_eq!(
        tracked(&offline),
        (0, 1),
        "a failed network fetch was refunded"
    );
    // The app is never limited, so its failures charge nothing.
    let app = send(
        &offline.host,
        "app",
        preview("https://example.com/acme/other"),
    );
    assert!(!app.ok, "{app:?}");
    assert_eq!(tracked(&offline), (0, 1));
    Ok(())
}

#[test]
fn a_cli_create_writes_no_copy_where_an_enabled_plugin_provides_it() -> TestResult {
    use domain::harness::HarnessId;
    let claude_only = || {
        let configuration = HarnessConfiguration::default();
        configuration.replace(true, [HarnessId::ClaudeCode]);
        configuration
    };
    let open = |root: &std::path::Path| -> TestResult<Host> {
        let library = root.join("library");
        std::fs::create_dir_all(&library)?;
        std::fs::create_dir_all(root.join("home/.claude"))?;
        crate::test_support::install_test_harness_stub(&root.join("home"), ".claude")?;
        let runtime = LibraryRuntime::open(
            resolve_library_location(&library)?,
            claude_only(),
            HarnessEnvironment::for_home(root.join("home")),
        )?;
        Ok(Host::new(Arc::new(runtime), LaneDriver::Inline).with_policy(|| AgentWritePolicy::On))
    };

    // The bytes this create stores, as a plugin would ship them.
    let scratch = tempfile::tempdir()?;
    let created = send(&open(scratch.path())?, "cli:test", create("Notes"));
    assert!(created.ok, "{created:?}");
    let entrypoint = storage::library_store::LibraryStore::open(scratch.path().join("library"))?
        .authoritative_snapshot()?
        .resources
        .into_iter()
        .next()
        .ok_or("no Resource")?
        .entrypoint_content
        .clone();

    let root = tempfile::tempdir()?;
    let home = root.path().join("home");
    let plugin = home.join(".claude/plugins/cache/acme/acme-tools/1.0.0");
    std::fs::create_dir_all(plugin.join("skills/notes"))?;
    std::fs::write(plugin.join("skills/notes/SKILL.md"), &entrypoint)?;
    std::fs::write(
        home.join(".claude/plugins/installed_plugins.json"),
        format!(
            "{{\"version\": 2, \"plugins\": {{\"acme-tools@acme\": [{{\"scope\": \"user\", \
             \"installPath\": {:?}}}]}}}}",
            plugin.display().to_string()
        ),
    )?;
    std::fs::write(
        home.join(".claude/settings.json"),
        "{\"enabledPlugins\": {\"acme-tools@acme\": true}}",
    )?;

    let created = send(&open(root.path())?, "cli:test", create("Notes"));
    assert!(created.ok, "{created:?}");
    assert_eq!(
        created.data.ok_or("create data")?["delivery"]["status"],
        "provided_by_plugin"
    );
    assert!(!home.join(".claude/skills/kitling/skills/notes").exists());
    Ok(())
}

/// An inline host reads no plugin record for a request that cannot deliver; a write
/// observes the plugins first, so its delivery decision never waits on them.
#[test]
fn an_inline_host_observes_plugins_only_before_a_write() -> TestResult {
    let (_library, runtime) = test_library(claude_code_only(), &[".claude"])?;
    let host =
        Host::new(Arc::new(runtime), LaneDriver::Inline).with_policy(|| AgentWritePolicy::On);
    assert!(!host.runtime().plugins_observed());

    let list = Request::ResourceList {
        kind: ResourceKind::Skill,
        query: String::new(),
        offset: 0,
        limit: 10,
    };
    for request in [Request::LibraryStatus, get("missing"), list] {
        let _ = send(&host, "cli:test", request);
        assert!(
            !host.runtime().plugins_observed(),
            "a read-only request reads no plugin record"
        );
    }

    let created = send(&host, "cli:test", create("Notes"));
    assert!(created.ok, "{created:?}");
    assert!(
        host.runtime().plugins_observed(),
        "the mutation observed first"
    );
    let delivery = &created.data.ok_or("create data")?["delivery"];
    assert_eq!(
        (&delivery["status"], &delivery["delivered"]),
        (
            &Value::from("attempted"),
            &serde_json::json!(["claude-code"])
        ),
        "the create decided delivery after the observation"
    );
    Ok(())
}

#[test]
fn an_explicit_install_to_a_plugin_provided_target_is_refused() -> TestResult {
    use domain::harness::HarnessId;
    let (
        TestLibrary {
            folder: _root,
            home,
            library,
        },
        runtime,
    ) = test_library(claude_code_only(), &[])?;
    let host =
        Host::new(Arc::new(runtime), LaneDriver::Inline).with_policy(|| AgentWritePolicy::On);
    // Claude Code is not set up yet, so the create delivers nothing.
    let created = send(&host, "cli:test", create("Notes"));
    assert!(created.ok, "{created:?}");
    let entrypoint = storage::library_store::LibraryStore::open(&library)?
        .authoritative_snapshot()?
        .resources
        .into_iter()
        .next()
        .ok_or("no Resource")?
        .entrypoint_content
        .clone();

    // Claude Code appears with a plugin that ships the same bytes, enabled.
    let plugin = home.join(".claude/plugins/cache/acme/acme-tools/1.0.0");
    std::fs::create_dir_all(plugin.join("skills/notes"))?;
    crate::test_support::install_test_harness_stub(&home, ".claude")?;
    std::fs::write(plugin.join("skills/notes/SKILL.md"), &entrypoint)?;
    std::fs::write(
        home.join(".claude/plugins/installed_plugins.json"),
        format!(
            "{{\"version\": 2, \"plugins\": {{\"acme-tools@acme\": [{{\"scope\": \"user\", \
             \"installPath\": {:?}}}]}}}}",
            plugin.display().to_string()
        ),
    )?;
    std::fs::write(
        home.join(".claude/settings.json"),
        "{\"enabledPlugins\": {\"acme-tools@acme\": true}}",
    )?;

    let installed = send(
        &host,
        "cli:test",
        Request::ResourceDeliver {
            kind: ResourceKind::Skill,
            selector: "notes".to_owned(),
            target: protocol::install_target::TargetQuery {
                harness: Some(HarnessId::ClaudeCode),
                scope: Some(domain::resource::Scope::User),
                ..protocol::install_target::TargetQuery::default()
            },
            if_match: None,
            expected_target_fingerprint: None,
        },
    );
    assert_eq!(code(&installed), Some(ErrorCode::Conflict), "{installed:?}");
    let message = &installed.error.as_ref().ok_or("no error")?.message;
    assert!(message.contains("provided_by_plugin"), "{message}");
    assert!(message.contains("acme-tools"), "{message}");
    assert!(!home.join(".claude/skills/kitling/skills/notes").exists());
    Ok(())
}

/// An agent restores an earlier version over the protocol: a stale etag, the current version,
/// and an agent without write access are each refused with their own code, and a restore
/// reaches the harness like any other change.
#[test]
fn an_agent_restores_an_earlier_version_and_it_is_delivered() -> TestResult {
    let (
        TestLibrary {
            folder: _root,
            home,
            ..
        },
        runtime,
    ) = test_library(claude_code_only(), &[".claude"])?;
    crate::test_support::install_test_harness_stub(&home, ".claude")?;
    let runtime = Arc::new(runtime);
    let host =
        Host::new(Arc::clone(&runtime), LaneDriver::Inline).with_policy(|| AgentWritePolicy::On);
    let delivered = home.join(".claude/skills/kitling/skills/review/SKILL.md");
    let created = send(&host, "agent:codex", create("Review"));
    assert!(created.ok, "{created:?}");
    let first = send(&host, "agent:codex", get("review"));
    let first_etag = first.etag.clone().ok_or("no etag")?;
    let first_revision = field(&first, "head_revision_id")
        .and_then(Value::as_str)
        .ok_or("no head_revision_id")?
        .to_owned();
    let changed = send(
        &host,
        "agent:codex",
        update("review", &first_etag, "# Notes\n\nWorse.\n"),
    );
    assert!(changed.ok, "{changed:?}");
    let current_etag = changed.etag.ok_or("no etag")?;
    runtime.run_until_idle();
    assert!(std::fs::read_to_string(&delivered)?.contains("Worse."));
    let restore = |revision_id: &str, if_match: &str| Request::ResourceRestore {
        kind: ResourceKind::Skill,
        selector: "review".to_owned(),
        revision_id: revision_id.to_owned(),
        if_match: if_match.to_owned(),
    };

    let stale = send(&host, "agent:codex", restore(&first_revision, &first_etag));
    assert_eq!(code(&stale), Some(ErrorCode::Conflict), "{stale:?}");

    let read_only =
        Host::new(Arc::clone(&runtime), LaneDriver::Inline).with_policy(|| AgentWritePolicy::Off);
    let refused = send(
        &read_only,
        "agent:codex",
        restore(&first_revision, &current_etag),
    );
    assert_eq!(
        code(&refused),
        Some(ErrorCode::ApprovalDenied),
        "{refused:?}"
    );

    let history = send(
        &host,
        "agent:codex",
        Request::ResourceHistory {
            kind: ResourceKind::Skill,
            selector: "review".to_owned(),
            include_unpublished: false,
            limit: 10,
        },
    );
    let head_revision = field(&history, "revisions")
        .and_then(|revisions| revisions[0]["revision_id"].as_str())
        .ok_or("no head revision")?
        .to_owned();
    let already = send(&host, "agent:codex", restore(&head_revision, &current_etag));
    assert_eq!(code(&already), Some(ErrorCode::Usage), "{already:?}");

    let restored = send(
        &host,
        "agent:codex",
        restore(&first_revision, &current_etag),
    );
    assert!(restored.ok, "{restored:?}");
    runtime.run_until_idle();
    assert!(!std::fs::read_to_string(&delivered)?.contains("Worse."));
    Ok(())
}

/// A file the user made at the Target is never replaced by a delivery: the user replaces or
/// keeps it in the app, as for automatic delivery.
#[test]
fn a_delivery_never_replaces_a_file_kitling_did_not_write() -> TestResult {
    use domain::harness::HarnessId;
    const MINE: &str = "---\nname: notes\ndescription: my own\n---\n# Mine\n";
    let (
        TestLibrary {
            folder: _root,
            home,
            ..
        },
        runtime,
    ) = test_library(claude_code_only(), &[])?;
    let host =
        Host::new(Arc::new(runtime), LaneDriver::Inline).with_policy(|| AgentWritePolicy::On);
    // Claude Code is not set up yet, so the create delivers nothing.
    let created = send(&host, "cli:test", create("Notes"));
    assert!(created.ok, "{created:?}");
    std::fs::create_dir_all(home.join(".claude"))?;
    crate::test_support::install_test_harness_stub(&home, ".claude")?;
    let mine = home.join(".claude/skills/kitling/skills/notes/SKILL.md");
    std::fs::create_dir_all(mine.parent().ok_or("no parent")?)?;
    std::fs::write(&mine, MINE)?;

    let delivered = send(
        &host,
        "cli:test",
        Request::ResourceDeliver {
            kind: ResourceKind::Skill,
            selector: "notes".to_owned(),
            target: protocol::install_target::TargetQuery {
                harness: Some(HarnessId::ClaudeCode),
                scope: Some(domain::resource::Scope::User),
                ..protocol::install_target::TargetQuery::default()
            },
            if_match: None,
            expected_target_fingerprint: None,
        },
    );

    assert_eq!(code(&delivered), Some(ErrorCode::Conflict), "{delivered:?}");
    assert!(
        delivered
            .error
            .as_ref()
            .is_some_and(|error| error.message.contains("holds files not written by Kitling")),
        "{delivered:?}"
    );
    assert_eq!(std::fs::read_to_string(&mine)?, MINE);
    Ok(())
}

/// The user's own instruction file is never replaced by an Instruction's delivery: like any
/// file Kitling did not write, the user replaces or keeps it in the app.
#[test]
fn a_delivery_never_replaces_the_users_own_instruction_file() -> TestResult {
    use domain::harness::HarnessId;
    const MINE: &str = "# My own guidance\n";
    let (
        TestLibrary {
            folder: _root,
            home,
            ..
        },
        runtime,
    ) = test_library(claude_code_only(), &[])?;
    let host =
        Host::new(Arc::new(runtime), LaneDriver::Inline).with_policy(|| AgentWritePolicy::On);
    // Claude Code is not set up yet, so the create delivers nothing.
    let created = send(
        &host,
        "cli:test",
        Request::ResourceCreate {
            kind: ResourceKind::Instruction,
            name: "Guidance".to_owned(),
            description: "House rules".to_owned(),
            content: "# Guidance\n".to_owned(),
            tags: Vec::new(),
            project_id: None,
            idempotency_key: None,
        },
    );
    assert!(created.ok, "{created:?}");
    std::fs::create_dir_all(home.join(".claude"))?;
    crate::test_support::install_test_harness_stub(&home, ".claude")?;
    let mine = home.join(".claude/CLAUDE.md");
    std::fs::write(&mine, MINE)?;

    let delivered = send(
        &host,
        "cli:test",
        Request::ResourceDeliver {
            kind: ResourceKind::Instruction,
            selector: "guidance".to_owned(),
            target: protocol::install_target::TargetQuery {
                harness: Some(HarnessId::ClaudeCode),
                scope: Some(domain::resource::Scope::User),
                ..protocol::install_target::TargetQuery::default()
            },
            if_match: None,
            expected_target_fingerprint: None,
        },
    );

    assert_eq!(code(&delivered), Some(ErrorCode::Conflict), "{delivered:?}");
    assert!(
        delivered
            .error
            .as_ref()
            .is_some_and(|error| error.message.contains("holds files not written by Kitling")),
        "{delivered:?}"
    );
    assert_eq!(std::fs::read_to_string(&mine)?, MINE);
    Ok(())
}

/// A delivery carrying a preview's fingerprint writes only while the target is as previewed,
/// and answers with what it changed as well as its outcome.
#[test]
fn a_delivery_writes_only_the_target_its_preview_saw() -> TestResult {
    use domain::harness::HarnessId;
    let (
        TestLibrary {
            folder: _root,
            home,
            ..
        },
        runtime,
    ) = test_library(claude_code_only(), &[])?;
    let host =
        Host::new(Arc::new(runtime), LaneDriver::Inline).with_policy(|| AgentWritePolicy::On);
    // Claude Code is not set up yet, so the create delivers nothing.
    let created = send(&host, "cli:test", create("Notes"));
    assert!(created.ok, "{created:?}");
    std::fs::create_dir_all(home.join(".claude"))?;
    crate::test_support::install_test_harness_stub(&home, ".claude")?;
    let target = || protocol::install_target::TargetQuery {
        harness: Some(HarnessId::ClaudeCode),
        scope: Some(domain::resource::Scope::User),
        ..protocol::install_target::TargetQuery::default()
    };
    let deliver = |expected: &str| Request::ResourceDeliver {
        kind: ResourceKind::Skill,
        selector: "notes".to_owned(),
        target: target(),
        if_match: None,
        expected_target_fingerprint: Some(expected.to_owned()),
    };
    let delivered_skill = home.join(".claude/skills/kitling/skills/notes/SKILL.md");

    let preview = send(
        &host,
        "cli:test",
        Request::ResourceDeliveryPreview {
            kind: ResourceKind::Skill,
            selector: "notes".to_owned(),
            target: target(),
            if_match: None,
        },
    );
    assert!(preview.ok, "{preview:?}");
    let fingerprint = field(&preview, "expected_target_fingerprint")
        .and_then(Value::as_str)
        .ok_or("no fingerprint")?
        .to_owned();
    assert!(!delivered_skill.exists(), "a preview writes nothing");

    let stale = send(&host, "cli:test", deliver("sha256:another-target"));
    assert_eq!(code(&stale), Some(ErrorCode::Conflict), "{stale:?}");
    assert_eq!(
        stale.error.as_ref().ok_or("no error")?.message,
        "the target changed since it was previewed; preview the delivery again"
    );
    assert!(!delivered_skill.exists());

    let delivered = send(&host, "cli:test", deliver(&fingerprint));
    assert!(delivered.ok, "{delivered:?}");
    assert!(field(&delivered, "outcome").is_some(), "{delivered:?}");
    assert_eq!(field(&delivered, "changes"), field(&preview, "changes"));
    assert!(delivered_skill.is_file());
    Ok(())
}

#[test]
fn a_project_instruction_refusal_reads_as_its_own_sentence() -> TestResult {
    use domain::harness::HarnessId;
    let (TestLibrary { folder: root, .. }, runtime) =
        test_library(claude_code_only(), &[".claude"])?;
    let project = root.path().join("demo");
    std::fs::create_dir_all(&project)?;
    std::fs::write(project.join("CLAUDE.md"), "# The project's own\n")?;
    let host =
        Host::new(Arc::new(runtime), LaneDriver::Inline).with_policy(|| AgentWritePolicy::On);
    let created = send(
        &host,
        "cli:test",
        Request::ResourceCreate {
            kind: ResourceKind::Instruction,
            name: "Project Conventions".to_owned(),
            description: "Conventions".to_owned(),
            content: "# Project Conventions\n".to_owned(),
            tags: Vec::new(),
            project_id: None,
            idempotency_key: None,
        },
    );
    assert!(created.ok, "{created:?}");
    let added = send(
        &host,
        "cli:test",
        Request::ProjectAdd {
            name: "demo".to_owned(),
            path: project.display().to_string(),
        },
    );
    assert!(added.ok, "{added:?}");

    let installed = send(
        &host,
        "cli:test",
        Request::ResourceDeliver {
            kind: ResourceKind::Instruction,
            selector: "Project Conventions".to_owned(),
            target: protocol::install_target::TargetQuery {
                harness: Some(HarnessId::ClaudeCode),
                project: Some("demo".to_owned()),
                ..protocol::install_target::TargetQuery::default()
            },
            if_match: None,
            expected_target_fingerprint: None,
        },
    );
    assert_eq!(code(&installed), Some(ErrorCode::Conflict), "{installed:?}");
    assert_eq!(
        installed.error.as_ref().ok_or("no error")?.message,
        "This project already has its own CLAUDE.md"
    );
    assert_eq!(
        std::fs::read_to_string(project.join("CLAUDE.md"))?,
        "# The project's own\n"
    );
    Ok(())
}

fn attempt(selector: &str, if_match: &str, content: &str) -> Request {
    let Request::ResourceUpdate {
        kind,
        selector,
        if_match,
        name,
        description,
        content,
        tags,
        ..
    } = update(selector, if_match, content)
    else {
        unreachable!("update builds a ResourceUpdate");
    };
    Request::ResourceUpdate {
        kind,
        selector,
        if_match,
        name,
        description,
        content,
        tags,
        publish: Some(false),
    }
}

fn publish(selector: &str, revision_id: &str, if_match: &str) -> Request {
    Request::ResourcePublish {
        kind: ResourceKind::Skill,
        selector: selector.to_owned(),
        revision_id: revision_id.to_owned(),
        if_match: if_match.to_owned(),
    }
}

fn delivering_fixture() -> TestResult<(Fixture, std::path::PathBuf)> {
    let (
        TestLibrary {
            folder: root, home, ..
        },
        runtime,
    ) = test_library(claude_code_only(), &[".claude"])?;
    let host =
        Host::new(Arc::new(runtime), LaneDriver::Inline).with_policy(|| AgentWritePolicy::On);
    let delivered = home.join(".claude/skills/kitling/skills/review/SKILL.md");
    Ok((Fixture { root, host }, delivered))
}

fn operation_kinds(fixture: &Fixture) -> TestResult<Vec<String>> {
    Ok(
        storage::library_store::LibraryStore::open(fixture.root.path().join("library"))?
            .operations(None)?
            .into_iter()
            .map(|operation| operation.kind)
            .collect(),
    )
}

#[test]
fn an_attempt_delivers_nothing_until_it_is_published() -> TestResult {
    let (fixture, delivered) = delivering_fixture()?;
    let host = &fixture.host;
    assert!(send(host, "cli:test", create("Review")).ok);
    let delivered_before = std::fs::read_to_string(&delivered)?;
    let read = send(host, "agent:claude-code", get("review"));
    let etag = read.etag.ok_or("etag")?;
    let head = revisions(host, "review")?
        .first()
        .ok_or("head")?
        .revision_id()
        .clone();
    let operations_before = operation_kinds(&fixture)?;

    let saved = send(
        host,
        "agent:claude-code",
        attempt("review", &etag, "# Review\nTry harder.\n"),
    );
    assert!(saved.ok, "{saved:?}");
    assert_eq!(field(&saved, "unpublished"), Some(&Value::Bool(true)));
    assert_eq!(
        field(&saved, "slug").and_then(Value::as_str),
        Some("review")
    );
    let revision_id = field(&saved, "revision_id")
        .and_then(Value::as_str)
        .ok_or("revision_id")?
        .to_owned();
    assert_ne!(revision_id, head.as_str());
    assert_eq!(
        saved.etag.as_deref(),
        Some(etag.as_str()),
        "the etag is still the published version's, the one publish needs"
    );

    assert_eq!(
        std::fs::read_to_string(&delivered)?,
        delivered_before,
        "the harness copy is untouched"
    );
    assert_eq!(
        field(&send(host, "agent:claude-code", get("review")), "content").and_then(Value::as_str),
        Some("# Review\n")
    );
    let history = revisions(host, "review")?;
    assert_eq!(
        history
            .iter()
            .map(|revision| revision.revision_id().clone())
            .collect::<Vec<_>>(),
        std::slice::from_ref(&head),
        "history without attempts is unchanged"
    );
    let operations = operation_kinds(&fixture)?;
    let added = &operations[operations_before.len()..];
    assert!(
        added.iter().all(|kind| kind != "adopt-native-resources"
            && kind != "install"
            && !kind.starts_with("install")),
        "{added:?}"
    );

    let published = send(
        host,
        "agent:claude-code",
        publish("review", &revision_id, &etag),
    );
    assert!(published.ok, "{published:?}");
    assert_eq!(
        field(&published, "head_revision_id").and_then(Value::as_str),
        Some(revision_id.as_str())
    );
    assert_ne!(published.etag.as_deref(), Some(etag.as_str()));
    assert!(
        std::fs::read_to_string(&delivered)?.ends_with("# Review\nTry harder.\n"),
        "delivery runs as for any new head"
    );
    Ok(())
}

#[test]
fn publishing_after_the_head_moved_is_a_conflict() -> TestResult {
    let (fixture, delivered) = delivering_fixture()?;
    let host = &fixture.host;
    assert!(send(host, "cli:test", create("Review")).ok);
    let etag = send(host, "agent:claude-code", get("review"))
        .etag
        .ok_or("etag")?;
    let saved = send(
        host,
        "agent:claude-code",
        attempt("review", &etag, "# Review\nTry.\n"),
    );
    let revision_id = field(&saved, "revision_id")
        .and_then(Value::as_str)
        .ok_or("revision_id")?
        .to_owned();
    let edited = send(
        host,
        "app",
        update("review", &etag, "# Review\nUser edit.\n"),
    );
    assert!(edited.ok, "{edited:?}");
    let current = edited.etag.ok_or("etag")?;

    let refused = send(
        host,
        "agent:claude-code",
        publish("review", &revision_id, &current),
    );
    assert_eq!(code(&refused), Some(ErrorCode::Conflict), "{refused:?}");
    assert!(std::fs::read_to_string(&delivered)?.ends_with("# Review\nUser edit.\n"));
    Ok(())
}

/// The history op lists published versions, and attempts too (marked) only when asked.
#[test]
fn resource_history_lists_attempts_only_when_asked() -> TestResult {
    let fixture = fixture(AgentWritePolicy::On)?;
    let host = &fixture.host;
    assert!(send(host, "cli:test", create("Review")).ok);
    let etag = send(host, "agent:codex", get("review"))
        .etag
        .ok_or("etag")?;
    let saved = send(
        host,
        "agent:codex",
        attempt("review", &etag, "# Review\nTry.\n"),
    );
    assert!(saved.ok, "{saved:?}");
    let history = |include_unpublished| {
        send(
            host,
            "agent:codex",
            Request::ResourceHistory {
                kind: ResourceKind::Skill,
                selector: "review".to_owned(),
                include_unpublished,
                limit: 10,
            },
        )
    };
    let published = history(false);
    let entries = field(&published, "revisions")
        .and_then(Value::as_array)
        .ok_or("revisions")?;
    assert_eq!(entries.len(), 1, "{published:?}");
    assert_eq!(entries[0]["unpublished"], false);
    let all = history(true);
    let entries = field(&all, "revisions")
        .and_then(Value::as_array)
        .ok_or("revisions")?;
    assert_eq!(entries.len(), 2, "{all:?}");
    assert_eq!(
        entries[0]["revision_id"],
        field(&saved, "revision_id").cloned().unwrap_or_default()
    );
    assert_eq!(entries[0]["unpublished"], true);
    assert_eq!(
        entries[0]["origin"],
        serde_json::json!({ "kind": "tried-by-agent", "agent": "codex" })
    );
    assert_eq!(entries[1]["unpublished"], false);
    Ok(())
}

/// Spending and reading transcripts, for every setting and caller: only agents are held to the
/// eval settings, a transcript needs both, the write policy never stands in for either, and
/// each refusal names the setting to turn on.
#[test]
fn spending_and_transcripts_follow_their_own_settings() -> TestResult {
    use super::{AgentPolicy, EVALS_OFF, TRANSCRIPTS_OFF, admit};
    use crate::preferences::{AgentEvalPolicy, AgentTranscriptPolicy};
    let agent = Actor::agent("claude-code")?;
    let cli = Actor::cli("terminal")?;
    for writes in [AgentWritePolicy::Off, AgentWritePolicy::On] {
        for evals in [AgentEvalPolicy::Off, AgentEvalPolicy::On] {
            for transcripts in [AgentTranscriptPolicy::Off, AgentTranscriptPolicy::On] {
                let policy = AgentPolicy {
                    writes,
                    evals,
                    transcripts,
                };
                let spend = match evals {
                    AgentEvalPolicy::On => None,
                    AgentEvalPolicy::Off => Some(EVALS_OFF),
                };
                let transcript = match (evals, transcripts) {
                    (AgentEvalPolicy::Off, _) => Some(EVALS_OFF),
                    (AgentEvalPolicy::On, AgentTranscriptPolicy::Off) => Some(TRANSCRIPTS_OFF),
                    (AgentEvalPolicy::On, AgentTranscriptPolicy::On) => None,
                };
                for (access, expected) in
                    [(Access::Spend, spend), (Access::ReadTranscript, transcript)]
                {
                    let refused = admit(access, &agent, policy).err();
                    assert_eq!(
                        refused
                            .as_ref()
                            .map(|error| (error.code, error.message.as_str())),
                        expected.map(|message| (ErrorCode::ApprovalDenied, message)),
                        "agent {access:?} under {policy:?}"
                    );
                    for caller in [&cli, &Actor::app()] {
                        assert_eq!(
                            admit(access, caller, policy),
                            Ok(()),
                            "{caller:?} {access:?} under {policy:?}"
                        );
                    }
                }
                // Trust is unchanged by the eval settings.
                assert_eq!(
                    admit(Access::Trust, &agent, policy).map_err(|error| error.code),
                    Err(ErrorCode::ApprovalRequired)
                );
            }
        }
    }
    assert!(EVALS_OFF.contains("Kitling → Settings → Agents → Agents can run evals"));
    assert!(
        TRANSCRIPTS_OFF.contains("Kitling → Settings → Agents → Agents can read eval transcripts")
    );
    Ok(())
}

#[test]
fn status_reports_the_agent_eval_settings_and_todays_spend() -> TestResult {
    use crate::preferences::{
        AgentEvalBudget, AgentEvalPolicy, AgentEvalSettings, AgentTranscriptPolicy, SpendLimit,
    };
    let Fixture { root: _root, host } = fixture(AgentWritePolicy::On)?;
    let off = send(&host, "agent:codex", Request::LibraryStatus);
    assert_eq!(
        field(&off, "agent_evals"),
        Some(&serde_json::json!({
            "enabled": false,
            "transcripts": false,
            "budget_per_run": { "tokens": 2_000_000 },
            "budget_per_day": { "tokens": 10_000_000 },
            "spent_today": { "tokens": 0 },
            "remaining_today": { "tokens": 10_000_000 },
        })),
        "{off:?}"
    );

    let settings = AgentEvalSettings {
        evals: AgentEvalPolicy::On,
        transcripts: AgentTranscriptPolicy::On,
        budget: AgentEvalBudget {
            per_run: SpendLimit {
                tokens: 50_000,
                usd_cents: Some(150),
            },
            per_day: SpendLimit {
                tokens: 200_000,
                usd_cents: Some(1_000),
            },
        },
    };
    // One fixed instant for the spend and the status, so the test never straddles midnight.
    let noon = || {
        chrono::TimeZone::with_ymd_and_hms(
            &chrono::FixedOffset::east_opt(0).unwrap_or_else(|| panic!("UTC")),
            2026,
            11,
            23,
            12,
            0,
            0,
        )
        .single()
        .unwrap_or_else(|| panic!("a valid time"))
    };
    let host = host.with_eval_settings(move || settings).with_clock(noon);
    crate::agent_spend::record_spend(
        host.runtime(),
        &Actor::agent("claude-code")?,
        &domain::eval_run::EvalRunId::try_new("run-1")?,
        engine::eval_records::AgentEvalSpend {
            tokens: 30_000,
            usd_micros: Some(2_500_000),
        },
        &noon(),
    )?;
    let on = send(&host, "agent:codex", Request::LibraryStatus);
    assert_eq!(
        field(&on, "agent_evals"),
        Some(&serde_json::json!({
            "enabled": true,
            "transcripts": true,
            "budget_per_run": { "tokens": 50_000, "usd": "1.50" },
            "budget_per_day": { "tokens": 200_000, "usd": "10.00" },
            "spent_today": { "tokens": 30_000, "usd": "2.50" },
            "remaining_today": { "tokens": 170_000, "usd": "7.50" },
        })),
        "{on:?}"
    );
    Ok(())
}

#[test]
fn only_a_typed_stale_resource_conflict_is_reworded() {
    use super::HostError;
    use engine::errors::FailureClass;
    let reviewed = "scripts/x.sh changed since it was reviewed; review it again";
    assert!(matches!(
        HostError::classified(&FailureClass::Conflict, reviewed.to_owned()),
        HostError::Failed(error) if error.message == reviewed
    ));
    assert!(matches!(
        HostError::classified(&FailureClass::StaleResource, "moved".to_owned()),
        HostError::StaleResource(error) if error.code == ErrorCode::Conflict
    ));
}
