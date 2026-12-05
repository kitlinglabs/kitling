//! Wire round-trips, golden fixtures, framing limits, and engine translation.

use std::io::Cursor;

use domain::{
    identifiers::{BundleDigest, ResourceId, RevisionId},
    lineage::{AuthoredDigest, Precondition},
    resource::ResourceKind,
};
use engine::{
    commands::LibraryCommand, ids::Generation, mutations::LibraryMutation, operation::Actor,
    prompts::PromptMutation, read_models::ResolvedResource,
};
use protocol::{
    SCHEMA,
    framing::{
        DEFAULT_MAX_FRAME_BYTES, FrameError, Hello, ProtocolRange, accept_hello, read_frame,
        write_frame,
    },
    request::{
        EngineContext, EngineRequest, FollowUp, Request, RequestEnvelope, parse_resource_etag,
        resource_etag,
    },
    response::{
        CandidatesDto, ErrorBody, ErrorCode, ProvenanceDto, ProvenanceKind, ResolvedDto,
        ResourceDto, Response, to_data,
    },
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const DIGEST: &str = "sha256:0000000000000000000000000000000000000000000000000000000000000000";

fn golden(name: &str) -> Result<Value, Box<dyn std::error::Error>> {
    let path = format!("{}/tests/golden/{name}", env!("CARGO_MANIFEST_DIR"));
    Ok(serde_json::from_str(&std::fs::read_to_string(path)?)?)
}

/// Decodes a golden file, checks it equals `expected`, and re-encodes it losslessly.
fn assert_golden<T>(name: &str, expected: &T) -> TestResult
where
    T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug,
{
    let value = golden(name)?;
    let decoded: T = serde_json::from_value(value.clone())?;
    assert_eq!(&decoded, expected, "{name} decodes to the expected message");
    assert_eq!(
        serde_json::to_value(&decoded)?,
        value,
        "{name} re-encodes unchanged"
    );
    Ok(())
}

fn context() -> EngineContext {
    EngineContext {
        generation: Generation::default(),
        now: "2026-09-26T00:00:00Z".to_owned(),
        now_ms: 1_790_000_000_000,
    }
}

fn resolved() -> Result<ResolvedResource, Box<dyn std::error::Error>> {
    Ok(ResolvedResource {
        resource_id: ResourceId::try_new("res-0001")?,
        kind: ResourceKind::Skill,
        name: "Code Review".to_owned(),
        slug: "code-review".to_owned(),
        head_revision_id: RevisionId::try_new("rev-0001")?,
        bundle_digest: BundleDigest::try_new(DIGEST)?,
        authored_digest: AuthoredDigest::try_new(DIGEST)?,
        updated_at: "2026-09-26T00:00:00Z".to_owned(),
    })
}

#[test]
fn golden_hello() -> TestResult {
    assert_golden(
        "hello.json",
        &Hello {
            schema: SCHEMA.to_owned(),
            protocol: ProtocolRange { min: 1, max: 1 },
            actor: Some("agent:codex".to_owned()),
            library: None,
        },
    )
}

#[test]
fn golden_resource_update_request() -> TestResult {
    assert_golden(
        "request_resource_update.json",
        &RequestEnvelope {
            schema: SCHEMA.to_owned(),
            actor: Some("cli:kitling".to_owned()),
            request: Request::ResourceUpdate {
                kind: ResourceKind::Skill,
                selector: "code-review".to_owned(),
                if_match: format!("rev-0001@{DIGEST}"),
                name: Some("Code Review".to_owned()),
                description: Some("Reviews diffs".to_owned()),
                content: Some("# Review\n".to_owned()),
                tags: Some(vec!["review".to_owned()]),
                publish: None,
            },
        },
    )
}

#[test]
fn golden_install_apply_request() -> TestResult {
    let mut envelope = RequestEnvelope::new(Request::InstallApply {
        kind: ResourceKind::Skill,
        selector: "code-review".to_owned(),
        target: Some("claude-code:user".to_owned()),
        target_root: Some("/Users/me/.claude".to_owned()),
        harness: None,
        scope: None,
        project: None,
        if_match: None,
        dry_run: true,
    });
    assert_golden("request_install_apply.json", &envelope)?;
    assert_golden(
        "request_install_discover.json",
        &RequestEnvelope::new(Request::InstallApply {
            kind: ResourceKind::Skill,
            selector: "code-review".to_owned(),
            target: None,
            target_root: None,
            harness: Some(domain::harness::HarnessId::ClaudeCode),
            scope: Some(domain::resource::Scope::Project),
            project: Some("app".to_owned()),
            if_match: None,
            dry_run: false,
        }),
    )?;
    envelope.actor = Some("robot:x".to_owned());
    assert_eq!(
        envelope.actor(&Actor::app()).map_err(|error| error.code),
        Err(ErrorCode::Usage)
    );
    Ok(())
}

#[test]
fn golden_resource_get_response() -> TestResult {
    let dto = ResourceDto {
        id: "res-0001".to_owned(),
        kind: ResourceKind::Skill,
        name: "Code Review".to_owned(),
        slug: "code-review".to_owned(),
        description: "Reviews diffs".to_owned(),
        tags: vec!["review".to_owned()],
        content: "# Review\n".to_owned(),
        format: domain::resource::RepresentationFormat::AgentSkill,
        head_revision_id: "rev-0001".to_owned(),
        bundle_digest: DIGEST.to_owned(),
        updated_at: "2026-09-26T00:00:00Z".to_owned(),
        provenance: ProvenanceDto {
            kind: ProvenanceKind::Upstream,
            label: "Received from acme/skills at commit 0123456".to_owned(),
            agent: None,
            source: Some("acme/skills".to_owned()),
            commit: Some("0123456789abcdef".to_owned()),
        },
        off: true,
    };
    let response = Response::success(to_data(&dto)?, Some(format!("authored:{DIGEST}")));
    assert_eq!(response.exit_code(), 0);
    assert_golden("response_resource_get.json", &response)
}

/// Turn off and Turn on name the Resource like any change and become one mutation each on the
/// resolved Resource; Turn off's reply counts what it removed and lists what stayed.
#[test]
fn golden_turn_off_request_and_reply() -> TestResult {
    let request = Request::ResourceTurnOff {
        kind: ResourceKind::Skill,
        selector: "code-review".to_owned(),
    };
    assert_golden(
        "request_resource_turn_off.json",
        &RequestEnvelope {
            schema: SCHEMA.to_owned(),
            actor: Some("agent:codex".to_owned()),
            request: request.clone(),
        },
    )?;
    let resource_id = ResourceId::try_new("res-0001")?;
    for (request, expected) in [
        (
            request,
            LibraryMutation::TurnOff {
                resource_ids: vec![resource_id.clone()],
            },
        ),
        (
            Request::ResourceTurnOn {
                kind: ResourceKind::Skill,
                selector: "code-review".to_owned(),
            },
            LibraryMutation::TurnOn {
                resource_ids: vec![resource_id.clone()],
            },
        ),
    ] {
        let EngineRequest::Resolve { then, .. } =
            request.into_engine(&context()).map_err(|e| e.message)?
        else {
            return Err("turning off or on must resolve first".into());
        };
        let (command, follow_up) = then
            .into_command(&resolved()?, Generation::default())
            .map_err(|e| e.message)?;
        assert!(
            matches!(&command, LibraryCommand::Mutate { mutation, .. } if *mutation == expected),
            "{command:?}"
        );
        assert_eq!(follow_up, FollowUp::Report);
    }
    let outcome = engine::mutations::MutationOutcome::TurnedOff {
        turned_off: vec![engine::mutations::TurnedOffResource {
            resource_id,
            removed: 2,
            left: vec![
                engine::mutations::CopyLeft {
                    harness: domain::harness::HarnessId::ClaudeCode,
                    reason: engine::mutations::CopyLeftReason::Own,
                },
                engine::mutations::CopyLeft {
                    harness: domain::harness::HarnessId::Cursor,
                    reason: engine::mutations::CopyLeftReason::Changed,
                },
            ],
        }],
        refused: Vec::new(),
    };
    let response = Response::success(
        to_data(&protocol::response::MutationDto::from(&outcome))?,
        None,
    );
    assert_golden("response_resource_turn_off.json", &response)
}

/// Every revision origin reads as one provenance: its kind, a plain label, and the agent,
/// source and commit it names. A Resource imported from a file reads its adoption as an import.
#[test]
#[allow(clippy::too_many_lines)] // One table row per origin.
fn provenance_names_where_the_current_content_came_from() -> TestResult {
    use domain::resource::ResourceOrigin;
    use domain::revision::RevisionOrigin;
    let provenance =
        |kind, label: &str, agent: Option<&str>, source: Option<&str>, commit: Option<&str>| {
            ProvenanceDto {
                kind,
                label: label.to_owned(),
                agent: agent.map(str::to_owned),
                source: source.map(str::to_owned),
                commit: commit.map(str::to_owned),
            }
        };
    let cases = [
        (
            Some(RevisionOrigin::EditedInKitling),
            ResourceOrigin::Created,
            provenance(
                ProvenanceKind::User,
                "Written by the user in Kitling",
                None,
                None,
                None,
            ),
        ),
        (
            Some(RevisionOrigin::AdoptedFromSource {
                path: "~/.claude/skills/review/SKILL.md".to_owned(),
            }),
            ResourceOrigin::AdoptedFromHarness,
            provenance(
                ProvenanceKind::Adopted,
                "Adopted from ~/.claude/skills/review/SKILL.md",
                None,
                Some("~/.claude/skills/review/SKILL.md"),
                None,
            ),
        ),
        (
            Some(RevisionOrigin::AdoptedFromSource {
                path: "review.md".to_owned(),
            }),
            ResourceOrigin::ImportedFromFile,
            provenance(
                ProvenanceKind::Imported,
                "Imported from review.md",
                None,
                Some("review.md"),
                None,
            ),
        ),
        (
            Some(RevisionOrigin::EditedInHarness {
                harness: domain::harness::HarnessId::ClaudeCode,
                path: "~/.claude/skills/kitling/skills/review".to_owned(),
            }),
            ResourceOrigin::Created,
            provenance(
                ProvenanceKind::Adopted,
                "Edited in claude-code at ~/.claude/skills/kitling/skills/review",
                None,
                Some("~/.claude/skills/kitling/skills/review"),
                None,
            ),
        ),
        (
            Some(RevisionOrigin::SavedFromHarness {
                harness: domain::harness::HarnessId::Cursor,
                path: "~/.cursor/skills/review".to_owned(),
            }),
            ResourceOrigin::Created,
            provenance(
                ProvenanceKind::Adopted,
                "Saved from cursor at ~/.cursor/skills/review before syncing",
                None,
                Some("~/.cursor/skills/review"),
                None,
            ),
        ),
        (
            Some(RevisionOrigin::ReceivedFromUpstream {
                source: "acme/skills".to_owned(),
                commit: "0123456789abcdef".to_owned(),
            }),
            ResourceOrigin::Created,
            provenance(
                ProvenanceKind::Upstream,
                "Received from acme/skills at commit 0123456",
                None,
                Some("acme/skills"),
                Some("0123456789abcdef"),
            ),
        ),
        (
            Some(RevisionOrigin::ReceivedFromSync {
                library: "Work Mac".to_owned(),
            }),
            ResourceOrigin::Created,
            provenance(
                ProvenanceKind::Sync,
                "Received from Work Mac through sync",
                None,
                Some("Work Mac"),
                None,
            ),
        ),
        (
            Some(RevisionOrigin::ChangedByAgent {
                agent: "claude-code".to_owned(),
            }),
            ResourceOrigin::Created,
            provenance(
                ProvenanceKind::Agent,
                "Changed by Claude",
                Some("claude-code"),
                None,
                None,
            ),
        ),
        (
            Some(RevisionOrigin::TriedByAgent {
                agent: "codex-mcp-client".to_owned(),
            }),
            ResourceOrigin::Created,
            provenance(
                ProvenanceKind::TriedByAgent,
                "Tried by Codex, not published",
                Some("codex-mcp-client"),
                None,
                None,
            ),
        ),
        (
            Some(RevisionOrigin::Merged),
            ResourceOrigin::Created,
            provenance(
                ProvenanceKind::Merged,
                "Merged from Kitling and a file outside it",
                None,
                None,
                None,
            ),
        ),
        (
            Some(RevisionOrigin::Restored {
                from_revision_id: RevisionId::try_new("rev-0001")?,
            }),
            ResourceOrigin::Created,
            provenance(
                ProvenanceKind::Restored,
                "Restored from an earlier version",
                None,
                None,
                None,
            ),
        ),
        (
            None,
            ResourceOrigin::Created,
            provenance(
                ProvenanceKind::Unknown,
                "An earlier change; where it came from wasn't recorded",
                None,
                None,
                None,
            ),
        ),
    ];
    for (origin, resource_origin, expected) in cases {
        assert_eq!(
            ProvenanceDto::new(origin.as_ref(), resource_origin),
            expected,
            "{origin:?}"
        );
    }
    let authored_elsewhere: Vec<ProvenanceKind> = [
        ProvenanceKind::User,
        ProvenanceKind::Adopted,
        ProvenanceKind::Imported,
        ProvenanceKind::Upstream,
        ProvenanceKind::Sync,
        ProvenanceKind::Agent,
        ProvenanceKind::TriedByAgent,
        ProvenanceKind::Merged,
        ProvenanceKind::Restored,
        ProvenanceKind::Unknown,
    ]
    .into_iter()
    .filter(|kind| kind.is_untrusted())
    .collect();
    assert_eq!(
        authored_elsewhere,
        [
            ProvenanceKind::Adopted,
            ProvenanceKind::Imported,
            ProvenanceKind::Upstream,
            ProvenanceKind::Agent,
            ProvenanceKind::TriedByAgent,
        ]
    );
    Ok(())
}

/// The authored etag an agent is given parses back to the same precondition, and the head
/// forms the app and older callers send still parse.
#[test]
fn resource_etags_round_trip_and_accept_head_forms() -> TestResult {
    let authored = AuthoredDigest::try_new(DIGEST)?;
    let etag = resource_etag(&authored);
    assert_eq!(etag, format!("authored:{DIGEST}"));
    assert_eq!(
        parse_resource_etag(&etag).map_err(|e| e.message)?,
        Precondition::Authored(authored)
    );
    assert_eq!(
        parse_resource_etag(&format!("rev-0001@{DIGEST}")).map_err(|e| e.message)?,
        Precondition::HeadAndBundle {
            head: RevisionId::try_new("rev-0001")?,
            bundle_digest: BundleDigest::try_new(DIGEST)?,
        }
    );
    assert_eq!(
        parse_resource_etag("rev-0001").map_err(|e| e.message)?,
        Precondition::Head(RevisionId::try_new("rev-0001")?)
    );
    for malformed in ["authored:", "authored:rev-0001", "authored:sha256:00"] {
        assert!(
            matches!(
                parse_resource_etag(malformed),
                Err(ErrorBody {
                    code: ErrorCode::Usage,
                    ..
                })
            ),
            "{malformed:?}"
        );
    }
    Ok(())
}

#[test]
fn golden_ambiguous_error_response() -> TestResult {
    let candidate = |id: &str, name: &str, slug: &str, etag: &str| ResolvedDto {
        id: id.to_owned(),
        kind: ResourceKind::Skill,
        name: name.to_owned(),
        slug: slug.to_owned(),
        etag: etag.to_owned(),
    };
    let response = Response::failure(
        ErrorBody::new(
            ErrorCode::Ambiguous,
            "\"LINT\" matches several Resources; select one by id",
        ),
        Some(to_data(&CandidatesDto {
            candidates: vec![
                candidate("res-0001", "Lint", "lint", "rev-0001"),
                candidate("res-0002", "LINT", "lint-2", "rev-0002"),
            ],
        })?),
    );
    assert_eq!(response.exit_code(), 2);
    assert_golden("response_error_ambiguous.json", &response)
}

#[test]
fn omitted_request_fields_take_their_documented_defaults() -> TestResult {
    let minimal: RequestEnvelope =
        serde_json::from_str(r#"{"schema":"kitling.cli/1","op":"prompt_list"}"#)?;
    assert_eq!(
        minimal.request,
        Request::PromptList {
            query: String::new(),
            offset: 0,
            limit: protocol::request::DEFAULT_PAGE_LIMIT,
        }
    );
    Ok(())
}

#[test]
fn frames_round_trip_and_enforce_the_size_limit() -> TestResult {
    let mut buffer = Vec::new();
    let hello = Hello::new(Some("cli:kitling".to_owned()));
    write_frame(&mut buffer, &hello, DEFAULT_MAX_FRAME_BYTES)?;
    buffer.extend_from_slice(b"\n\r\n");
    write_frame(&mut buffer, &hello, DEFAULT_MAX_FRAME_BYTES)?;
    assert_eq!(String::from_utf8(buffer.clone())?.lines().count(), 4);

    let mut reader = Cursor::new(buffer);
    for _ in 0..2 {
        let read: Option<Hello> = read_frame(&mut reader, DEFAULT_MAX_FRAME_BYTES)?;
        assert_eq!(read.as_ref(), Some(&hello));
    }
    assert_eq!(
        read_frame::<_, Hello>(&mut reader, DEFAULT_MAX_FRAME_BYTES)?,
        None
    );

    let oversized = format!("{{\"schema\":\"{}\"}}\n", "x".repeat(64));
    let result = read_frame::<_, Value>(&mut Cursor::new(oversized.into_bytes()), 32);
    assert!(matches!(
        result,
        Err(FrameError::TooLarge { max_bytes: 32 })
    ));
    assert!(matches!(
        write_frame(&mut Vec::new(), &"x".repeat(64), 32),
        Err(FrameError::TooLarge { .. })
    ));
    let truncated = read_frame::<_, Value>(&mut Cursor::new(b"{\"a\":1}".to_vec()), 32);
    assert!(matches!(truncated, Err(FrameError::Truncated)));
    let garbage = read_frame::<_, Value>(&mut Cursor::new(b"nope\n".to_vec()), 32);
    assert!(matches!(garbage, Err(FrameError::Json(_))));
    Ok(())
}

#[test]
fn the_handshake_negotiates_a_version_and_an_actor() -> TestResult {
    let (welcome, actor) = accept_hello(&Hello::new(None)).map_err(|error| error.message)?;
    assert_eq!((welcome.protocol, actor.as_str()), (1, "cli:unknown"));
    let (_, actor) =
        accept_hello(&Hello::new(Some("agent:codex".to_owned()))).map_err(|error| error.message)?;
    assert_eq!(actor.as_str(), "agent:codex");

    let future = Hello {
        protocol: ProtocolRange { min: 2, max: 3 },
        ..Hello::new(None)
    };
    assert_eq!(
        accept_hello(&future)
            .map(|_| ())
            .map_err(|error| error.code),
        Err(ErrorCode::Usage)
    );
    let foreign = Hello {
        schema: "other/1".to_owned(),
        ..Hello::new(None)
    };
    assert!(accept_hello(&foreign).is_err());
    assert_eq!(
        ProtocolRange { min: 1, max: 4 }.negotiate(ProtocolRange { min: 2, max: 9 }),
        Some(4)
    );
    Ok(())
}

/// A socket client can never claim the app actor, and a per-request override can only narrow
/// the session actor: an agent session stays an agent, a CLI session never becomes the app.
#[test]
fn socket_actors_cannot_escalate_to_the_app_or_across_classes() -> TestResult {
    let app_hello = Hello::new(Some("app".to_owned()));
    assert_eq!(
        accept_hello(&app_hello)
            .map(|_| ())
            .map_err(|error| error.code),
        Err(ErrorCode::Usage)
    );

    let override_as = |session: &Actor, actor: &str| {
        let mut envelope = RequestEnvelope::new(Request::Status);
        envelope.actor = Some(actor.to_owned());
        envelope
            .actor(session)
            .map(|actor| actor.as_str().to_owned())
    };
    let agent = Actor::agent("codex")?;
    for widened in ["app", "cli:terminal"] {
        assert_eq!(
            override_as(&agent, widened).map_err(|error| error.code),
            Err(ErrorCode::ApprovalDenied),
            "agent session overriding to {widened}"
        );
    }
    assert_eq!(
        override_as(&agent, "agent:other").map_err(|error| error.message),
        Ok("agent:other".to_owned())
    );
    let cli = Actor::cli("terminal")?;
    assert_eq!(
        override_as(&cli, "app").map_err(|error| error.code),
        Err(ErrorCode::ApprovalDenied)
    );
    assert_eq!(
        override_as(&cli, "agent:codex").map_err(|error| error.message),
        Ok("agent:codex".to_owned())
    );
    assert_eq!(
        override_as(&Actor::app(), "cli:kitling").map_err(|error| error.message),
        Ok("cli:kitling".to_owned())
    );
    Ok(())
}

/// The host never writes files for a client: a frame still carrying the removed `plan_out`
/// field is refused instead of silently planning without saving.
#[test]
fn a_frame_with_the_removed_plan_out_field_is_a_usage_error() -> TestResult {
    let frame = serde_json::json!({
        "schema": SCHEMA, "op": "install_plan", "kind": "skill", "selector": "review",
        "target": "claude-code:user", "target_root": "/tmp/x", "plan_out": "/etc/passwd"
    });
    let refused = RequestEnvelope::from_frame(frame.clone()).map_err(|error| error.code);
    assert_eq!(refused.map(|_| ()), Err(ErrorCode::Usage));
    let mut accepted = frame;
    accepted.as_object_mut().ok_or("object")?.remove("plan_out");
    assert!(RequestEnvelope::from_frame(accepted).is_ok());
    Ok(())
}

/// Wire Harness ids must already be known to the process; an unknown one is a usage error and is
/// never interned, so no client can exhaust the process's Harness key interner.
#[test]
fn unknown_wire_harness_ids_are_refused_without_interning() {
    let frame = |harness: &str| {
        serde_json::json!({
            "schema": SCHEMA, "op": "install_apply", "kind": "skill", "selector": "review",
            "harness": harness, "dry_run": true
        })
    };
    let unknown = "wire-only-harness-0001";
    assert_eq!(
        RequestEnvelope::from_frame(frame(unknown))
            .map(|_| ())
            .map_err(|error| error.code),
        Err(ErrorCode::Usage)
    );
    assert!(
        domain::harness::without_interning(|| domain::harness::HarnessId::parse(unknown)).is_err(),
        "the refused id was not interned"
    );
    assert!(RequestEnvelope::from_frame(frame("claude-code")).is_ok());
}

#[test]
fn creates_carry_their_idempotency_key_into_the_engine() -> TestResult {
    let request = Request::ResourceCreate {
        kind: ResourceKind::Skill,
        name: "n".to_owned(),
        description: String::new(),
        content: "c".to_owned(),
        tags: Vec::new(),
        project_id: None,
        idempotency_key: Some("req-1".to_owned()),
    };
    let EngineRequest::Command(command) = request.into_engine(&context()).map_err(|e| e.message)?
    else {
        return Err("create must be a direct command".into());
    };
    let LibraryCommand::Mutate {
        mutation: LibraryMutation::CreateResource {
            idempotency_key, ..
        },
        ..
    } = *command
    else {
        return Err("create must be a CreateResource mutation".into());
    };
    assert_eq!(
        idempotency_key.map(|key| key.as_str().to_owned()),
        Some("req-1".to_owned())
    );

    let bad_key = Request::ResourceCreate {
        kind: ResourceKind::Skill,
        name: "n".to_owned(),
        description: String::new(),
        content: "c".to_owned(),
        tags: Vec::new(),
        project_id: None,
        idempotency_key: Some("has space".to_owned()),
    };
    assert_eq!(
        bad_key
            .into_engine(&context())
            .map(|_| ())
            .map_err(|e| e.code),
        Err(ErrorCode::Usage)
    );
    Ok(())
}

#[test]
fn updates_resolve_first_and_carry_the_if_match_precondition() -> TestResult {
    let request = Request::ResourceUpdate {
        kind: ResourceKind::Skill,
        selector: "code-review".to_owned(),
        if_match: format!("rev-0002@{DIGEST}"),
        name: Some("Code Review".to_owned()),
        description: Some(String::new()),
        content: Some("# New".to_owned()),
        tags: Some(Vec::new()),
        publish: None,
    };
    let EngineRequest::Resolve { selector, then } =
        request.into_engine(&context()).map_err(|e| e.message)?
    else {
        return Err("update must resolve first".into());
    };
    assert_eq!(selector.value, "code-review");
    let (command, follow_up) = then
        .into_command(&resolved()?, Generation::default())
        .map_err(|e| e.message)?;
    assert_eq!(follow_up, FollowUp::Report);
    let LibraryCommand::Mutate {
        mutation:
            LibraryMutation::UpdateResource {
                input,
                precondition,
            },
        ..
    } = command
    else {
        return Err("update must be an UpdateResource mutation".into());
    };
    assert_eq!(input.id.as_str(), "res-0001");
    assert_eq!(
        precondition,
        Precondition::HeadAndBundle {
            head: RevisionId::try_new("rev-0002")?,
            bundle_digest: BundleDigest::try_new(DIGEST)?,
        }
    );
    Ok(())
}

#[test]
fn dry_runs_only_plan_and_proposals_apply_as_updates() -> TestResult {
    let delete = Request::ResourceDelete {
        kind: ResourceKind::Skill,
        selector: "code-review".to_owned(),
        if_match: "rev-0001".to_owned(),
        dry_run: true,
    };
    let EngineRequest::Resolve { then, .. } =
        delete.into_engine(&context()).map_err(|e| e.message)?
    else {
        return Err("delete must resolve first".into());
    };
    let (command, follow_up) = then
        .into_command(&resolved()?, Generation::default())
        .map_err(|e| e.message)?;
    assert!(matches!(
        command,
        LibraryCommand::PrepareResourceDeletion { .. }
    ));
    assert_eq!(follow_up, FollowUp::Report);

    let propose = Request::ResourcePropose {
        kind: ResourceKind::Skill,
        selector: "code-review".to_owned(),
        if_match: None,
        proposal_id: Some("proposal-1".to_owned()),
        name: Some("Code Review".to_owned()),
        description: Some(String::new()),
        content: Some("# Proposed".to_owned()),
        tags: Some(Vec::new()),
    };
    let EngineRequest::Resolve { then, .. } =
        propose.into_engine(&context()).map_err(|e| e.message)?
    else {
        return Err("a proposal must resolve first".into());
    };
    let (command, _) = then
        .into_command(&resolved()?, Generation::default())
        .map_err(|e| e.message)?;
    let LibraryCommand::Mutate {
        mutation:
            LibraryMutation::UpdateResource {
                input,
                precondition,
            },
        ..
    } = command
    else {
        return Err("a proposal applies as an update".into());
    };
    assert_eq!(
        precondition.head().map(RevisionId::as_str),
        Some("rev-0001"),
        "at the resolved head"
    );
    assert_eq!(input.content, "# Proposed");
    Ok(())
}

#[test]
fn prompt_deletes_require_a_well_formed_if_match() -> TestResult {
    let delete = Request::PromptDelete {
        id: "prompt-1".to_owned(),
        if_match: "abc@2026-09-26T00:00:00Z".to_owned(),
    };
    let EngineRequest::PromptMutation(mutation) =
        delete.into_engine(&context()).map_err(|e| e.message)?
    else {
        return Err("prompt delete must be a prompt mutation".into());
    };
    let PromptMutation::Delete { expected, .. } = *mutation else {
        return Err("prompt delete must be a Delete".into());
    };
    assert_eq!(
        (expected.digest.as_str(), expected.updated_at.as_str()),
        ("abc", "2026-09-26T00:00:00Z")
    );
    let malformed = Request::PromptDelete {
        id: "prompt-1".to_owned(),
        if_match: "no-separator".to_owned(),
    };
    assert_eq!(
        malformed
            .into_engine(&context())
            .map(|_| ())
            .map_err(|e| e.code),
        Err(ErrorCode::Usage)
    );
    let half = Request::ProposalList {
        kind: Some(ResourceKind::Skill),
        selector: None,
        limit: 10,
    };
    assert_eq!(
        half.into_engine(&context()).map(|_| ()).map_err(|e| e.code),
        Err(ErrorCode::Usage)
    );
    Ok(())
}

#[test]
fn every_error_code_maps_to_its_documented_exit_status() {
    // Pins the 1-8 table in the crate docs; exit 0 is reserved for success.
    for (code, exit) in [
        (ErrorCode::Internal, 1),
        (ErrorCode::Usage, 2),
        (ErrorCode::Ambiguous, 2),
        (ErrorCode::NotFound, 3),
        (ErrorCode::Conflict, 4),
        (ErrorCode::Busy, 5),
        (ErrorCode::RecoveryRequired, 6),
        (ErrorCode::ApprovalRequired, 7),
        (ErrorCode::ApprovalDenied, 7),
        (ErrorCode::SetupRequired, 7),
        (ErrorCode::AppUnavailable, 8),
    ] {
        assert_eq!(code.exit_code(), exit, "{code:?}");
    }
}

#[test]
fn golden_folder_import_request_carries_the_review() -> TestResult {
    let envelope = RequestEnvelope::new(Request::Import {
        path: "/Users/me/skills/release-notes".to_owned(),
        review: Some(protocol::request::InstallReview {
            digest: DIGEST.to_owned(),
            allow: vec![domain::trust::FileApproval {
                path: "SKILL.md".to_owned(),
                digest: "d2".to_owned(),
                kind: domain::trust::ApprovalKind::Executable,
            }],
            deny: vec![domain::trust::FileApproval {
                path: "SKILL.md".to_owned(),
                digest: "d2".to_owned(),
                kind: domain::trust::ApprovalKind::Permissions,
            }],
            skip_targets: vec!["cursor:user:user".to_owned()],
        }),
    });
    assert_golden("request_import_folder.json", &envelope)?;
    let EngineRequest::Command(command) = envelope.request.into_engine(&context())? else {
        return Err("a folder import is a command".into());
    };
    let LibraryCommand::Mutate {
        mutation: LibraryMutation::ImportFolder { reviewed, .. },
        ..
    } = *command
    else {
        return Err("a reviewed import is a folder import".into());
    };
    assert_eq!(reviewed.bundle_digest, Some(BundleDigest::try_new(DIGEST)?));
    assert_eq!(reviewed.allowed.len(), 1);
    assert_eq!(reviewed.declined.len(), 1);
    assert_eq!(
        reviewed.excluded_target_ids,
        vec!["cursor:user:user".to_owned()]
    );
    Ok(())
}

#[test]
fn golden_install_preview_response() -> TestResult {
    use engine::install_preview::{
        InstallDecision, InstallPreview, Permission, PermissionsAsk, PreviewFile, PreviewSkipped,
        PreviewTarget, SkippedKind,
    };
    let preview = InstallPreview {
        address: "/Users/me/skills/release-notes".to_owned(),
        commit: None,
        kind: ResourceKind::Skill,
        name: "release-notes".to_owned(),
        description: "Writes notes.\u{200B}".to_owned(),
        name_taken: false,
        linkable: None,
        replaceable: None,
        same_files: false,
        keep_both_slug: None,
        bundle_digest: BundleDigest::try_new(DIGEST)?,
        files: vec![
            PreviewFile {
                path: "SKILL.md".to_owned(),
                size: 64,
                executable: false,
                digest: "d2".to_owned(),
            },
            PreviewFile {
                path: "scripts/x.sh".to_owned(),
                size: 20,
                executable: true,
                digest: "d1".to_owned(),
            },
        ],
        skipped: vec![PreviewSkipped {
            path: ".git".to_owned(),
            kind: SkippedKind::VersionControl,
        }],
        targets: vec![PreviewTarget {
            target_id: "cursor:user:user".to_owned(),
            harness: domain::harness::HarnessId::Cursor,
            label: "Cursor · User".to_owned(),
            reads_folder_of: None,
        }],
        project_name: None,
        project_id: None,
        flags: vec![domain::trust::TrustFlag {
            kind: domain::trust::TrustFlagKind::Executable,
            path: "scripts/x.sh".to_owned(),
            line: None,
            detail: None,
        }],
        decisions: vec![InstallDecision {
            path: "SKILL.md".to_owned(),
            digest: "d2".to_owned(),
            permissions: Some(PermissionsAsk::Fields(vec![Permission {
                field: "allowed-tools".to_owned(),
                value: "Bash(git push:*)".to_owned(),
                entries: vec!["Bash(git push:*)".to_owned()],
            }])),
        }],
        licence: None,
    };
    let dto = protocol::install_preview::InstallPreviewDto::from(&preview);
    let response = Response::success(to_data(&dto)?, None);
    assert_golden("response_install_preview.json", &response)?;
    let text = serde_json::to_string(&response)?.to_lowercase();
    for word in ["safe", "verified", "no issues"] {
        assert!(!text.contains(word), "preview copy says {word}");
    }
    let clean = protocol::install_preview::InstallPreviewDto::from(&InstallPreview {
        flags: Vec::new(),
        ..preview
    });
    assert_eq!(
        clean.summary,
        "No flags. Flags are hints. Read what you install."
    );
    Ok(())
}

#[test]
fn a_source_proposal_is_validated_before_it_reaches_the_engine() -> TestResult {
    let request: Request = serde_json::from_value(serde_json::json!({
        "op": "source_propose",
        "url": "https://github.com/acme/skills",
        "reference": "main",
        "path": "skills"
    }))?;
    let EngineRequest::ContextMutation(mutation) = request.into_engine(&context())? else {
        return Err("a source proposal is a proposal".into());
    };
    let engine::contexts::ContextMutation::ProposeSource { source } = *mutation else {
        return Err("a source proposal stores a source".into());
    };
    assert_eq!(source.url.as_str(), "https://github.com/acme/skills");
    for (url, reference, path) in [
        ("ssh://-oProxyCommand=x/y", None, None),
        ("https://github.com/acme/skills", Some("-u"), None),
        (
            "https://github.com/acme/skills",
            Some("main:refs/heads/x"),
            None,
        ),
        ("https://github.com/acme/skills", None, Some(":(top)")),
    ] {
        let request = Request::SourcePropose {
            url: url.to_owned(),
            reference: reference.map(str::to_owned),
            path: path.map(str::to_owned),
        };
        let error = request.into_engine(&context()).err().ok_or("accepted")?;
        assert_eq!(error.code, ErrorCode::Usage, "{url} {reference:?} {path:?}");
    }
    Ok(())
}

#[test]
fn golden_source_requests() -> TestResult {
    assert_golden(
        "request_source_preview.json",
        &RequestEnvelope {
            schema: SCHEMA.to_owned(),
            actor: Some("cli:kitling".to_owned()),
            request: Request::SourcePreview {
                url: "https://github.com/acme/skills".to_owned(),
                reference: Some("main".to_owned()),
                path: Some("skills".to_owned()),
            },
        },
    )?;
    assert_golden(
        "request_source_check.json",
        &RequestEnvelope {
            schema: SCHEMA.to_owned(),
            actor: Some("agent:codex".to_owned()),
            request: Request::SourceCheck {
                source: "source-1".to_owned(),
            },
        },
    )
}

/// A source with its last update check on the wire: the error is the typed, redacted text the
/// check recorded, and an offered update is only offered.
#[test]
fn golden_source_status_response() -> TestResult {
    use domain::upstream::{CommitId, ProposedSource, UpstreamMember, UpstreamPin, UpstreamSource};
    use engine::upstream::{
        UpdateCheckErrorKind, UpstreamCheck, UpstreamMemberStatus, UpstreamSourceStatus,
    };
    let kind = ProposedSource::parse(
        "https://github.com/acme/skills",
        Some("main"),
        Some("skills"),
    )?
    .kind();
    let pin = |fill: char, digit: char| -> Result<UpstreamPin, Box<dyn std::error::Error>> {
        Ok(UpstreamPin {
            commit: CommitId::parse(&fill.to_string().repeat(40))?,
            upstream_digest: BundleDigest::try_new(format!(
                "sha256:{}",
                digit.to_string().repeat(64)
            ))?,
        })
    };
    let resource_id = ResourceId::try_new("res-0001")?;
    let status = UpstreamSourceStatus {
        identity: kind.identity(),
        source: UpstreamSource {
            id: domain::identifiers::UpstreamSourceId::try_new("source-1")?,
            kind,
            pin: pin('a', '0')?,
            members: vec![UpstreamMember {
                resource_id: resource_id.clone(),
                upstream_path: Some(domain::upstream::UpstreamPath::parse("notes")?),
            }],
        },
        members: vec![UpstreamMemberStatus {
            resource_id,
            name: "release-notes".to_owned(),
            description: String::new(),
            kind: Some(domain::resource::ResourceKind::Skill),
            upstream_path: Some(domain::upstream::UpstreamPath::parse("notes")?),
            locally_modified: Some(false),
            updates: engine::upstream::FollowState::Following,
        }],
        last_check: Some(UpstreamCheck {
            checked_at_ms: 1_790_000_000_000,
            last_error: Some(
                "the source could not be reached: fatal: unable to access 'https://***@github.com/'"
                    .to_owned(),
            ),
            error_kind: Some(UpdateCheckErrorKind::Offline),
            available: Some(pin('b', '1')?),
            changed_members: vec![ResourceId::try_new("res-0001")?],
            new_members: Vec::new(),
            notified_at_ms: None,
            paused: false,
        }),
    };
    let response = Response::success(to_data(&protocol::sources::SourceDto::from(&status))?, None);
    assert_golden("response_source_status.json", &response)
}

/// `source_preview`'s data: the source, the commit it resolved to, one entry per member folder
/// (a refusal sanitised), and the entries left out.
#[test]
fn golden_source_preview_response() -> TestResult {
    use domain::upstream::{CommitId, ProposedSource, UpstreamPath, UpstreamPin};
    use engine::install_preview::InstallRefusal;
    use engine::upstream::{UpstreamInstallPreview, UpstreamMemberPreview};
    let kind = ProposedSource::parse("https://github.com/acme/skills", Some("main"), None)?.kind();
    let preview = UpstreamInstallPreview {
        kind,
        pin: UpstreamPin {
            commit: CommitId::parse(&"a".repeat(40))?,
            upstream_digest: BundleDigest::try_new(format!("sha256:{}", "0".repeat(64)))?,
        },
        members: vec![
            UpstreamMemberPreview {
                upstream_path: Some(UpstreamPath::parse("notes")?),
                preview: Err(InstallRefusal::NothingToInstall),
            },
            UpstreamMemberPreview {
                upstream_path: Some(UpstreamPath::parse("tool")?),
                preview: Err(InstallRefusal::Refused("bad\u{202E}name".to_owned())),
            },
        ],
        yours: Vec::new(),
    };
    let dto = protocol::sources::SourcePreviewDto::new(&preview, &["link\u{200B}".to_owned()]);
    let response = Response::success(to_data(&dto)?, None);
    assert_golden("response_source_preview.json", &response)
}

/// Trust flag kinds are additive on the wire: every kind keeps its kebab-case name and label, so
/// a client reading the install preview sees a new kind as a new name, never a renamed one.
#[test]
fn golden_trust_flag_kinds() -> TestResult {
    let kinds = domain::trust::TrustFlagKind::ALL
        .into_iter()
        .map(|kind| (kind, kind.label().to_owned()))
        .collect::<Vec<_>>();
    assert_golden("trust_flag_kinds.json", &kinds)
}

/// 5.1: `publish: false` saves an attempt instead of applying the update, and `resource_publish`
/// publishes one under the published version's etag.
#[test]
fn an_unpublished_update_saves_an_attempt_and_publish_publishes_it() -> TestResult {
    let command = |request: Request| -> Result<LibraryCommand, Box<dyn std::error::Error>> {
        let EngineRequest::Resolve { then, .. } =
            request.into_engine(&context()).map_err(|e| e.message)?
        else {
            return Err("a Resource request resolves first".into());
        };
        let (command, follow_up) = then
            .into_command(&resolved()?, Generation::default())
            .map_err(|e| e.message)?;
        assert_eq!(follow_up, FollowUp::Report);
        Ok(command)
    };
    let attempt: Request = serde_json::from_value(serde_json::json!({
        "op": "resource_update", "kind": "skill", "selector": "code-review",
        "if_match": "rev-0002", "name": "Code Review", "description": "",
        "content": "# Try", "tags": [], "publish": false
    }))?;
    let LibraryCommand::Mutate {
        mutation:
            LibraryMutation::SaveAttempt {
                input,
                precondition,
            },
        ..
    } = command(attempt)?
    else {
        return Err("publish false must save an attempt".into());
    };
    assert_eq!(input.content, "# Try");
    assert_eq!(
        precondition,
        Precondition::Head(RevisionId::try_new("rev-0002")?)
    );

    let publish: Request = serde_json::from_value(serde_json::json!({
        "op": "resource_publish", "kind": "skill", "selector": "code-review",
        "revision_id": "rev-0003", "if_match": "rev-0002"
    }))?;
    let LibraryCommand::Mutate {
        mutation:
            LibraryMutation::PublishAttempt {
                resource_id,
                revision_id,
                precondition,
            },
        ..
    } = command(publish)?
    else {
        return Err("resource_publish must publish the attempt".into());
    };
    assert_eq!(resource_id.as_str(), "res-0001");
    assert_eq!(revision_id.as_str(), "rev-0003");
    assert_eq!(
        precondition,
        Precondition::Head(RevisionId::try_new("rev-0002")?)
    );

    let history: Request = serde_json::from_value(serde_json::json!({
        "op": "resource_history", "kind": "skill", "selector": "code-review",
        "include_unpublished": true
    }))?;
    assert!(matches!(
        command(history)?,
        LibraryCommand::ReadResourceRevisions {
            include_unpublished: true,
            limit: 20,
            ..
        }
    ));
    Ok(())
}

/// The fields the host fills on a mutation (`slug`, `delivery`, `waiting_for_you`) and on a
/// started eval run (`run_id`, `state`, `budget_usd`) come after the DTO's own fields, in the
/// order and spelling clients already read.
#[test]
fn host_filled_fields_keep_their_wire_bytes() -> TestResult {
    use domain::harness::HarnessId;
    use protocol::{
        evals::{
            CannotRunDto, EvalCasesDto, EvalEstimateDto, EvalPlanDto, EvalStartedDto,
            EvalStartedState, RemainingTodayDto,
        },
        response::{DeliveryDto, MutationDto, WaitingDto},
    };

    let committed = engine::mutations::MutationOutcome::Resource {
        resource_id: ResourceId::try_new("res_1")?,
    };
    let mut mutation = MutationDto::from(&committed);
    "review".clone_into(&mut mutation.slug);
    mutation.delivery = Some(DeliveryDto::Attempted {
        delivered: vec![HarnessId::ClaudeCode],
        failed: Vec::new(),
        collisions: vec![HarnessId::Codex],
    });
    mutation.waiting_for_you = vec![
        WaitingDto::Permissions {
            request_id: "req_1".to_owned(),
            adds: vec!["Bash(git:*)".to_owned()],
            message: "wait".to_owned(),
            url: "kitling://approval/permissions.req_1".to_owned(),
        },
        WaitingDto::ModelInvocation {
            message: "off".to_owned(),
            url: "kitling://approval/model-invocation.res_1".to_owned(),
        },
    ];
    assert_eq!(
        serde_json::to_string(&mutation)?,
        r#"{"outcome":"resource","resource_id":"res_1","slug":"review","delivery":{"status":"attempted","delivered":["claude-code"],"failed":[],"collisions":["codex"]},"waiting_for_you":[{"kind":"permissions","request_id":"req_1","adds":["Bash(git:*)"],"message":"wait","url":"kitling://approval/permissions.req_1"},{"kind":"model_invocation","message":"off","url":"kitling://approval/model-invocation.res_1"}]}"#
    );
    let decoded: MutationDto = serde_json::from_value(to_data(&mutation)?)?;
    assert_eq!(decoded, mutation);
    mutation.delivery = Some(DeliveryDto::Deferred);
    mutation.waiting_for_you.clear();
    assert_eq!(
        serde_json::to_string(&mutation)?,
        r#"{"outcome":"resource","resource_id":"res_1","slug":"review","delivery":{"status":"deferred"}}"#
    );

    let started = EvalStartedDto {
        plan: EvalPlanDto {
            skill: "review".to_owned(),
            revision_id: "rev_2".to_owned(),
            baseline_revision_id: None,
            harnesses: vec![HarnessId::ClaudeCode],
            cannot_run: vec![CannotRunDto {
                harness: HarnessId::Codex,
                reason: "not signed in".to_owned(),
            }],
            cases: EvalCasesDto {
                tuning: 3,
                held_out: 1,
            },
            trials: 2,
            first_pass_trials: 8,
            estimate: EvalEstimateDto {
                tokens: 240_000,
                tokens_per_trial: 30_000,
                from_earlier_runs: false,
            },
            fits_budget: true,
            remaining_today: RemainingTodayDto { tokens: 500_000 },
            notes: Vec::new(),
            waiting_for_you: Vec::new(),
        },
        run_id: "run_1".to_owned(),
        state: EvalStartedState::Running,
        budget_usd: None,
    };
    assert_eq!(
        serde_json::to_string(&started)?,
        r#"{"skill":"review","revision_id":"rev_2","baseline_revision_id":null,"harnesses":["claude-code"],"cannot_run":[{"harness":"codex","reason":"not signed in"}],"cases":{"tuning":3,"held_out":1},"trials":2,"first_pass_trials":8,"estimate":{"tokens":240000,"tokens_per_trial":30000,"from_earlier_runs":false},"fits_budget":true,"remaining_today":{"tokens":500000},"notes":[],"run_id":"run_1","state":"running","budget_usd":null}"#
    );
    let decoded: EvalStartedDto = serde_json::from_value(to_data(&started)?)?;
    assert_eq!(decoded, started);
    Ok(())
}

/// Asserts `dto` encodes to exactly the bytes of the hand-written `expected` object.
fn assert_wire<T: Serialize>(dto: &T, expected: &Value) -> TestResult {
    assert_eq!(
        serde_json::to_string(&to_data(dto)?)?,
        serde_json::to_string(expected)?
    );
    Ok(())
}

#[test]
fn typed_status_and_plan_fields_keep_their_wire_words() -> TestResult {
    use domain::harness::HarnessId;
    use protocol::install_preview::{PreviewFileMode, PreviewSkippedReason};
    use protocol::response::{AgentWritesDto, ArtifactDto};

    assert_eq!(serde_json::to_string(&AgentWritesDto::On)?, r#""on""#);
    assert_eq!(serde_json::to_string(&AgentWritesDto::Off)?, r#""off""#);
    assert_eq!(
        serde_json::to_string(&PreviewFileMode::Executable)?,
        r#""0755""#
    );
    assert_eq!(
        serde_json::to_string(&PreviewFileMode::Regular)?,
        r#""0644""#
    );
    for (reason, word) in [
        (PreviewSkippedReason::Link, "link"),
        (PreviewSkippedReason::SpecialFile, "special_file"),
        (PreviewSkippedReason::VersionControl, "version_control"),
    ] {
        assert_eq!(serde_json::to_value(reason)?, Value::from(word));
        assert_eq!(
            serde_json::from_value::<PreviewSkippedReason>(Value::from(word))?,
            reason
        );
    }
    assert_wire(
        &ArtifactDto {
            artifact_id: "a1".to_owned(),
            display_path: "~/.claude/skills/x".to_owned(),
            harnesses: vec![HarnessId::ClaudeCode, HarnessId::Codex],
        },
        &serde_json::json!({
            "artifact_id": "a1",
            "display_path": "~/.claude/skills/x",
            "harnesses": ["claude-code", "codex"],
        }),
    )
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "the DTO and its expected wire object read side by side"
)]
fn eval_results_encode_to_the_documented_object() -> TestResult {
    use domain::harness::HarnessId;
    use protocol::evals::{
        EvalArmDto, EvalMeasureDto, EvalResultCaseDto, EvalResultsDto, EvalScorePartsDto,
        EvalSpendDto, FailingTrialDto, GraderMissDto, HeldOutResultDto, InfrastructureFailureDto,
        OldNewDto, TradeoffDto,
    };

    let mut results = EvalResultsDto {
        run_id: "run-1".to_owned(),
        skill: "deploy".to_owned(),
        status: "completed".to_owned(),
        verdict: "better".to_owned(),
        check: "passed".to_owned(),
        comparable_with_previous_run: true,
        suite_changed: false,
        revision_id: Some("rev-2".to_owned()),
        baseline_revision_id: None,
        score: OldNewDto {
            old: None,
            new: Some(80),
        },
        parts: EvalScorePartsDto {
            triggers: EvalMeasureDto {
                pct: OldNewDto {
                    old: None,
                    new: Some(90),
                },
                change: None,
            },
            task: EvalMeasureDto {
                pct: OldNewDto {
                    old: None,
                    new: Some(70),
                },
                change: None,
            },
            quality_pct: OldNewDto {
                old: None,
                new: Some(90),
            },
        },
        tokens_per_task: OldNewDto {
            old: None,
            new: Some(1200),
        },
        idle_tokens: OldNewDto {
            old: Some(10),
            new: None,
        },
        tuning_verdict: "better".to_owned(),
        cases: vec![
            EvalResultCaseDto {
                case_id: "c1".to_owned(),
                kind: "task".to_owned(),
                harness: HarnessId::ClaudeCode,
                baseline: None,
                candidate: Some("2 of 3".to_owned()),
                change: "improved".to_owned(),
                failing: vec![FailingTrialDto {
                    trial_id: "t1".to_owned(),
                    failed: vec![GraderMissDto {
                        grader: "file exists".to_owned(),
                        reason: "missing".to_owned(),
                    }],
                    excerpt: None,
                }],
                more_failing: 2,
            },
            EvalResultCaseDto {
                case_id: "c2".to_owned(),
                kind: "should_load".to_owned(),
                harness: HarnessId::Codex,
                baseline: Some("1 of 1".to_owned()),
                candidate: Some("1 of 1".to_owned()),
                change: "same".to_owned(),
                failing: Vec::new(),
                more_failing: 0,
            },
        ],
        held_out: None,
        infrastructure_failures: vec![
            InfrastructureFailureDto {
                harness: HarnessId::ClaudeCode,
                version: "new".to_owned(),
                reason: "timed out".to_owned(),
                case_id: Some("c1".to_owned()),
                held_out: false,
            },
            InfrastructureFailureDto {
                harness: HarnessId::ClaudeCode,
                version: "old".to_owned(),
                reason: "timed out".to_owned(),
                case_id: None,
                held_out: true,
            },
        ],
        spend: EvalSpendDto {
            run_tokens: 5,
            spent_today_tokens: 6,
            remaining_today_tokens: 7,
        },
        notes: vec!["n".to_owned()],
        tradeoff: None,
        previous_run_id: None,
        arms: None,
        suite_digest: None,
    };
    let concise = serde_json::json!({
        "run_id": "run-1",
        "skill": "deploy",
        "status": "completed",
        "verdict": "better",
        "check": "passed",
        "comparable_with_previous_run": true,
        "suite_changed": false,
        "revision_id": "rev-2",
        "baseline_revision_id": null,
        "score": { "old": null, "new": 80 },
        "parts": {
            "triggers": { "pct": { "old": null, "new": 90 }, "change": null },
            "task": { "pct": { "old": null, "new": 70 }, "change": null },
            "quality_pct": { "old": null, "new": 90 }
        },
        "tokens_per_task": { "old": null, "new": 1200 },
        "idle_tokens": { "old": 10, "new": null },
        "tuning_verdict": "better",
        "cases": [
            {
                "case_id": "c1", "kind": "task", "harness": "claude-code",
                "baseline": null, "candidate": "2 of 3", "change": "improved",
                "failing": [{
                    "trial_id": "t1",
                    "failed": [{ "grader": "file exists", "reason": "missing" }],
                }],
                "more_failing": 2,
            },
            {
                "case_id": "c2", "kind": "should_load", "harness": "codex",
                "baseline": "1 of 1", "candidate": "1 of 1", "change": "same",
            },
        ],
        "held_out": null,
        "infrastructure_failures": [
            { "harness": "claude-code", "version": "new", "reason": "timed out", "case_id": "c1" },
            { "harness": "claude-code", "version": "old", "reason": "timed out", "held_out": true },
        ],
        "spend": { "run_tokens": 5, "spent_today_tokens": 6, "remaining_today_tokens": 7 },
        "notes": ["n"],
    });
    assert_wire(&results, &concise)?;

    results.cases.truncate(1);
    results.cases[0].failing[0].excerpt = Some("tail".to_owned());
    results.held_out = Some(HeldOutResultDto {
        cases: 2,
        baseline: None,
        candidate: Some("1 of 2".to_owned()),
        verdict: "worse".to_owned(),
    });
    results.tradeoff = Some(TradeoffDto {
        score_delta: 3,
        tokens_per_task_change_pct: -4,
        idle_tokens_delta: 5,
    });
    results.previous_run_id = Some("run-0".to_owned());
    results.arms = Some(vec![EvalArmDto {
        version: "new".to_owned(),
        harness: HarnessId::ClaudeCode,
        model: "m".to_owned(),
        effort: None,
        harness_version: "1.0".to_owned(),
        trials: 3,
    }]);
    results.suite_digest = Some(None);
    let mut detailed = concise;
    detailed["cases"] = serde_json::json!([{
        "case_id": "c1", "kind": "task", "harness": "claude-code",
        "baseline": null, "candidate": "2 of 3", "change": "improved",
        "failing": [{
            "trial_id": "t1",
            "failed": [{ "grader": "file exists", "reason": "missing" }],
            "excerpt": "tail",
        }],
        "more_failing": 2,
    }]);
    detailed["held_out"] = serde_json::json!({ "cases": 2, "baseline": null, "candidate": "1 of 2", "verdict": "worse" });
    detailed["tradeoff"] = serde_json::json!({
        "score_delta": 3, "tokens_per_task_change_pct": -4, "idle_tokens_delta": 5,
    });
    detailed["previous_run_id"] = Value::from("run-0");
    detailed["arms"] = serde_json::json!([{
        "version": "new", "harness": "claude-code", "model": "m", "harness_version": "1.0",
        "trials": 3,
    }]);
    detailed["suite_digest"] = Value::Null;
    assert_wire(&results, &detailed)?;
    results.suite_digest = Some(Some("sha256:abc".to_owned()));
    detailed["suite_digest"] = Value::from("sha256:abc");
    assert_wire(&results, &detailed)
}

#[test]
fn suite_saves_and_busy_refusals_encode_to_the_documented_objects() -> TestResult {
    use protocol::evals::{EvalBusyDto, EvalSuiteSavedDto, RunningEvalDto};
    use protocol::response::WaitingDto;

    let waiting = WaitingDto::EvalSuite {
        change: "remove".to_owned(),
        message: "ask the user".to_owned(),
        case_id: Some("c1".to_owned()),
    };
    assert_wire(
        &EvalSuiteSavedDto {
            skill: "deploy".to_owned(),
            saved: true,
            added: vec!["c3".to_owned()],
            changed: Vec::new(),
            removed: vec!["c2".to_owned()],
            etag: "rev-3".to_owned(),
            waiting_for_you: vec![waiting.clone()],
        },
        &serde_json::json!({
            "skill": "deploy",
            "saved": true,
            "added": ["c3"],
            "changed": [],
            "removed": ["c2"],
            "etag": "rev-3",
            "waiting_for_you": [serde_json::to_value(&waiting)?],
        }),
    )?;

    let mut busy = EvalBusyDto {
        running: RunningEvalDto {
            started_by: "user".to_owned(),
            skill: "deploy".to_owned(),
            trial: None,
            of: None,
            run_id: None,
        },
    };
    assert_wire(
        &busy,
        &serde_json::json!({
            "running": { "started_by": "user", "skill": "deploy", "trial": null, "of": null },
        }),
    )?;
    busy.running.trial = Some(3);
    busy.running.of = Some(8);
    busy.running.run_id = Some("run-1".to_owned());
    assert_wire(
        &busy,
        &serde_json::json!({
            "running": {
                "started_by": "user", "skill": "deploy", "trial": 3, "of": 8, "run_id": "run-1",
            },
        }),
    )
}

/// A drafted task carries its fixtures and file checks in the words drafting uses, a trigger
/// case carries neither, and `eval_suite_save` takes a drafted case back as it came.
#[test]
fn drafted_cases_carry_task_files_and_save_takes_them_back() -> TestResult {
    use domain::eval_suite::{CaseFixture, RegexPattern, WorkspacePath};
    use domain::eval_suite_reader::{DraftCase, DraftKind, FileCheck};
    use protocol::evals::{EvalCaseInput, EvalDraftedCaseDto, EvalFileCheckDto};

    let task = EvalDraftedCaseDto::from(&DraftCase {
        id: None,
        prompt: "Write poem.md".to_owned(),
        kind: DraftKind::Task {
            passes_when: Some("poem.md holds a haiku".to_owned()),
            fixtures: vec![CaseFixture {
                path: WorkspacePath::try_new("notes/rain.md")?,
                content: b"rain\n".to_vec(),
            }],
            checks: vec![
                FileCheck::Exists(WorkspacePath::try_new("poem.md")?),
                FileCheck::Matches(RegexPattern::try_new("(?i)rain")?),
            ],
        },
    });
    let task_wire = serde_json::json!({
        "prompt": "Write poem.md",
        "kind": "task",
        "passes_when": "poem.md holds a haiku",
        "fixtures": [{ "path": "notes/rain.md", "content": "rain\n" }],
        "checks": [
            { "kind": "file_exists", "path": "poem.md" },
            { "kind": "files_match", "pattern": "(?i)rain" },
        ],
    });
    assert_wire(&task, &task_wire)?;
    assert_wire(
        &EvalDraftedCaseDto::from(&DraftCase {
            id: None,
            prompt: "Fix my build.".to_owned(),
            kind: DraftKind::ShouldNotLoad,
        }),
        &serde_json::json!({ "prompt": "Fix my build.", "kind": "should_not_load" }),
    )?;

    let input: EvalCaseInput = serde_json::from_value(task_wire)?;
    assert_eq!(input.fixtures, task.fixtures);
    assert_eq!(
        input.checks,
        [
            EvalFileCheckDto::FileExists {
                path: "poem.md".to_owned()
            },
            EvalFileCheckDto::FilesMatch {
                pattern: "(?i)rain".to_owned()
            },
        ]
    );
    let trigger: EvalCaseInput = serde_json::from_value(serde_json::json!({ "prompt": "Hi" }))?;
    assert!(trigger.fixtures.is_empty() && trigger.checks.is_empty());
    assert!(
        serde_json::from_value::<EvalCaseInput>(serde_json::json!({
            "prompt": "Hi",
            "kind": "task",
            "checks": [{ "kind": "file_missing", "path": "a" }],
        }))
        .is_err(),
        "an unknown check kind is refused"
    );
    Ok(())
}
