use super::fixtures::agent_scan;
use super::*;
use domain::{
    discovery::{
        DiscoveredResource, DiscoveryDiagnostic, DiscoveryDiagnosticKind, DiscoveryLocation,
        DiscoveryReport,
    },
    resource::{RepresentationFormat, ResourceKind, Scope},
};

#[test]
fn single_transaction_adoption_shows_activity_instead_of_zero_progress() {
    let mut session = SetupSession::restored(false, false);
    session.receive_scan(Some(agents_scan(227)), Ok(summary(227, 227, 0)));
    let batch = session
        .begin_auto_adoption()
        .unwrap_or_else(|| panic!("automatic adoption should start"));
    assert_eq!(session.state(), SetupState::Adopting);
    assert_eq!(session.primary_action(), None);
    assert_eq!(
        session.adoption_progress(),
        Some(SetupAdoptionProgress {
            completed: 0,
            total: 227
        })
    );
    let ids = batch
        .iter()
        .map(|candidate| candidate.item.id.clone())
        .collect::<Vec<_>>();
    session.finish_auto_adoption_batch(session.current_adoption_batch(), &ids, Ok(adopted(0)));
    assert_eq!(session.state(), SetupState::Complete);
    assert_eq!(session.primary_action(), Some(SetupAction::ReturnToLibrary));
    assert!(session.adoption_progress().is_none());
}

const fn summary(found: u64, safe: u64, review: u64) -> SetupScanSummary {
    SetupScanSummary {
        found_count: found,
        safe_to_add_count: safe,
        needs_review_count: review,
        already_in_library_count: 0,
        harnesses: Vec::new(),
    }
}

/// A scan of `count` safe-to-add agents.
fn agents_scan(count: u64) -> DiscoveryScan {
    let mut scan = agent_scan("agent-0");
    for index in 1..count {
        let next = agent_scan(&format!("agent-{index}"));
        scan.report.items.extend(next.report.items);
        scan.candidates.extend(next.candidates);
    }
    scan
}

/// Starts automatic adoption and finishes its whole first batch with `result`.
fn adopt_first_batch(session: &mut SetupSession, result: Result<SetupAdoptionOutcome, SetupError>) {
    let batch = session
        .begin_auto_adoption()
        .unwrap_or_else(|| panic!("automatic adoption should start"));
    let ids = batch
        .iter()
        .map(|candidate| candidate.item.id.clone())
        .collect::<Vec<_>>();
    session.finish_auto_adoption_batch(session.current_adoption_batch(), &ids, result);
}

const fn adopted(remaining_review_count: u64) -> SetupAdoptionOutcome {
    SetupAdoptionOutcome {
        remaining_review_count,
        failed_candidates: Vec::new(),
    }
}

fn candidate(session: &SetupSession, candidate_id: &str) -> DiscoveryCandidate {
    session
        .scan
        .as_ref()
        .and_then(|scan| {
            scan.candidates
                .iter()
                .find(|candidate| candidate.item.id == candidate_id)
        })
        .cloned()
        .unwrap_or_else(|| panic!("candidate {candidate_id} should remain in the setup scan"))
}

/// A source scan whose report carries diagnostics of `kinds`. The one place tests build
/// report diagnostics.
fn diagnostics_scan(checked: &str, kinds: &[DiscoveryDiagnosticKind]) -> DiscoveryScan {
    DiscoveryScan {
        report: DiscoveryReport {
            scanned_at: checked.to_owned(),
            items: Vec::new(),
            diagnostics: kinds
                .iter()
                .cloned()
                .map(DiscoveryDiagnostic::new)
                .collect(),
            excluded_surfaces: Vec::new(),
        },
        candidates: Vec::new(),
    }
}

#[test]
fn skipped_items_are_a_quiet_note_not_a_refresh_failure() {
    let mut session = SetupSession::restored(true, false);
    session.receive_scan(Some(diagnostics_scan("first", &[])), Ok(summary(0, 0, 0)));
    session.begin_source_scan(true);
    session.receive_scan(
        Some(diagnostics_scan(
            "partial",
            &[DiscoveryDiagnosticKind::BrokenSymlink],
        )),
        Ok(summary(0, 0, 0)),
    );
    assert!(session.source_scan_error().is_none());
    assert_eq!(
        crate::library_status::library_data_error_kind(
            false,
            &crate::library_session::LibraryOpen::default(),
            session.source_scan_error().is_some(),
            &crate::library_session::LibraryWatchStatus::Watching,
        ),
        None,
        "an untracked broken link must not show the refresh banner"
    );
    assert!(!session.source_scan_requested());
}

/// The Harnesses page's broken-link lines come from the last scan, in every build: each folder
/// with how many broken links it skipped.
#[test]
fn broken_links_are_counted_by_folder() {
    let mut session = SetupSession::restored(true, false);
    let mut scan = diagnostics_scan("now", &[]);
    let link = |path: &str| {
        DiscoveryDiagnostic::new(DiscoveryDiagnosticKind::BrokenSymlink)
            .at(std::path::PathBuf::from(path))
    };
    scan.report.diagnostics = vec![
        link("/home/.pi/agent/skills/a"),
        link("/home/.pi/agent/skills/b"),
        link("/home/.codex/skills/c"),
        DiscoveryDiagnostic::new(DiscoveryDiagnosticKind::SpecialFileAtRoot)
            .at(std::path::PathBuf::from("/home/.codex/skills/d")),
    ];
    session.receive_scan(Some(scan), Ok(summary(0, 0, 0)));
    assert_eq!(
        session.broken_link_folders(),
        vec![
            (std::path::PathBuf::from("/home/.codex/skills"), 1),
            (std::path::PathBuf::from("/home/.pi/agent/skills"), 2),
        ]
    );
}

#[test]
fn partial_scans_update_last_checked() {
    let mut session = SetupSession::restored(true, false);
    session.receive_scan(Some(diagnostics_scan("first", &[])), Ok(summary(0, 0, 0)));
    session.receive_scan(
        Some(diagnostics_scan(
            "partial",
            &[DiscoveryDiagnosticKind::SpecialFileAtRoot],
        )),
        Ok(summary(0, 0, 0)),
    );
    assert_eq!(
        session.source_scan_last_checked().map(String::as_str),
        Some("partial")
    );
}

#[test]
fn an_unscannable_harness_is_a_refresh_failure_and_keeps_last_checked() {
    let mut session = SetupSession::restored(true, false);
    session.receive_scan(Some(diagnostics_scan("first", &[])), Ok(summary(0, 0, 0)));
    session.begin_source_scan(true);
    session.receive_scan(
        Some(diagnostics_scan(
            "unavailable",
            &[
                DiscoveryDiagnosticKind::DiscoveryUnavailable {
                    scope: Scope::User,
                    harness_name: "Codex".to_owned(),
                },
                DiscoveryDiagnosticKind::BrokenSymlink,
            ],
        )),
        Ok(summary(0, 0, 0)),
    );
    assert_eq!(
        session.source_scan_error(),
        Some(&SetupError::HarnessUnavailable(vec![
            crate::setup::UnreadableHarnessFolder {
                harness_name: "Codex".to_owned(),
                path: None,
            }
        ]))
    );
    assert_eq!(
        crate::library_status::library_data_error_kind(
            false,
            &crate::library_session::LibraryOpen::default(),
            session.source_scan_error().is_some(),
            &crate::library_session::LibraryWatchStatus::Watching,
        ),
        Some(crate::library_status::LibraryDataErrorKind::Refresh),
        "a Harness that could not be scanned at all shows the refresh banner"
    );
    assert_eq!(
        session.source_scan_last_checked().map(String::as_str),
        Some("first")
    );
    assert!(!session.source_scan_requested());

    session.begin_source_scan(true);
    session.receive_scan(
        Some(diagnostics_scan("recovered", &[])),
        Ok(summary(0, 0, 0)),
    );
    assert!(session.source_scan_error().is_none());
    assert_eq!(
        session.source_scan_last_checked().map(String::as_str),
        Some("recovered")
    );
}

#[test]
fn failed_scans_still_report_a_refresh_failure_and_keep_last_checked() {
    let mut session = SetupSession::restored(true, false);
    session.receive_scan(Some(diagnostics_scan("first", &[])), Ok(summary(0, 0, 0)));
    session.receive_scan(None, Err(SetupError::ScanFailed("unavailable".into())));
    assert!(session.source_scan_error().is_some());
    assert_eq!(
        crate::library_status::library_data_error_kind(
            false,
            &crate::library_session::LibraryOpen::default(),
            session.source_scan_error().is_some(),
            &crate::library_session::LibraryWatchStatus::Watching,
        ),
        Some(crate::library_status::LibraryDataErrorKind::Refresh),
    );
    assert_eq!(
        session.source_scan_last_checked().map(String::as_str),
        Some("first")
    );
}

#[test]
fn setup_completes_with_internal_diagnostics_without_user_review() {
    let mut session = SetupSession::restored(false, false);
    session.receive_scan(None, Ok(summary(9, 0, 9)));
    assert_eq!(session.state(), SetupState::Complete);
    assert_eq!(session.primary_action(), Some(SetupAction::ReturnToLibrary));
    assert_eq!(session.summary().needs_review_count, 9);

    session.retry();
    session.receive_scan(Some(agents_scan(1)), Ok(summary(10, 1, 9)));
    adopt_first_batch(&mut session, Ok(adopted(9)));
    assert_eq!(session.state(), SetupState::Complete);
}

#[test]
fn automatic_adoption_accepts_conflicting_readable_sources() {
    let mut scan = agent_scan("changed-agent");
    scan.candidates[0].item.status = DiscoveryStatus::Conflict;
    scan.report.items[0] = scan.candidates[0].item.clone();
    let summary = SetupScanSummary::from_discovery_report(&scan.report);
    assert_eq!(summary.safe_to_add_count, 1);
    let mut session = SetupSession::restored(false, false);
    session.receive_scan(Some(scan), Ok(summary));
    let Some(batch) = session.begin_auto_adoption() else {
        panic!("readable copies should resolve automatically");
    };
    assert_eq!(batch.len(), 1);
    session.finish_auto_adoption_batch(
        session.current_adoption_batch(),
        &[batch[0].item.id.clone()],
        Ok(SetupAdoptionOutcome {
            remaining_review_count: 0,
            failed_candidates: Vec::new(),
        }),
    );
    assert_eq!(session.state(), SetupState::Complete);
    assert_eq!(
        candidate(&session, "changed-agent").item.status,
        DiscoveryStatus::Adopted
    );
    assert!(session.begin_auto_adoption().is_none());
}

#[test]
fn first_start_never_requires_manual_review() {
    let mut session = SetupSession::restored(false, false);
    assert_eq!(session.state(), SetupState::Scanning);

    for (summary, state) in [
        (summary(3, 2, 1), SetupState::Ready),
        (summary(2, 0, 2), SetupState::Complete),
        (summary(0, 0, 0), SetupState::Ready),
    ] {
        session.retry();
        session.receive_scan(None, Ok(summary));
        assert_eq!(session.state(), state);
        assert_eq!(session.primary_action(), Some(SetupAction::ReturnToLibrary));
    }
}

#[test]
fn skipped_setup_can_resume_scanning() {
    let mut session = SetupSession::restored(false, false);
    session.skip();
    assert_eq!(session.state(), SetupState::Skipped);

    session.retry();
    assert_eq!(session.state(), SetupState::Scanning);
}

#[test]
fn skip_holds_against_a_batch_in_flight_and_later_scans() {
    let mut session = SetupSession::restored(false, false);
    session.receive_scan(Some(agent_scan("agent")), Ok(summary(1, 1, 0)));
    assert!(session.begin_auto_adoption().is_some());
    session.skip();
    assert!(!session.is_auto_adopting());
    session.finish_auto_adoption_batch(
        session.current_adoption_batch(),
        &["agent".to_owned()],
        Ok(adopted(0)),
    );
    assert_eq!(session.state(), SetupState::Skipped);
    session.receive_scan(Some(agent_scan("agent")), Ok(summary(1, 1, 0)));
    assert_eq!(session.state(), SetupState::Skipped);
    assert!(session.begin_auto_adoption().is_none());

    session.retry();
    session.receive_scan(Some(agent_scan("agent")), Ok(summary(1, 1, 0)));
    assert!(session.begin_auto_adoption().is_some());
}

/// An answer of the batch Skip left behind does not apply to the batch a retry started over
/// the same copies: only the current batch's answer moves Setup.
#[test]
fn an_old_batch_answer_does_not_settle_the_retried_batch() {
    let rejected = || {
        Ok(SetupAdoptionOutcome {
            remaining_review_count: 1,
            failed_candidates: vec![SetupAdoptionFailure {
                candidate_id: "agent".into(),
                reason: SetupAdoptionFailureReason::Rejected,
            }],
        })
    };
    let mut session = SetupSession::restored(false, false);
    session.receive_scan(Some(agent_scan("agent")), Ok(summary(1, 1, 0)));
    assert!(session.begin_auto_adoption().is_some());
    let old = session.current_adoption_batch();
    session.skip();
    session.retry();
    session.receive_scan(Some(agent_scan("agent")), Ok(summary(1, 1, 0)));
    assert!(session.begin_auto_adoption().is_some());
    let current = session.current_adoption_batch();

    session.finish_auto_adoption_batch(old, &["agent".to_owned()], rejected());
    assert!(
        session.is_auto_adopting(),
        "the old batch's answer settled the retried batch"
    );
    assert_eq!(session.adoption_failure("agent"), None);
    session.finish_auto_adoption_batch(current, &["agent".to_owned()], Ok(adopted(0)));
    assert_eq!(session.state(), SetupState::Complete);
}

#[test]
fn errors_retry_and_adoption_errors_remain_recoverable() {
    let mut session = SetupSession::restored(false, false);
    session.receive_scan(None, Err(SetupError::ScanFailed("scan failed".into())));
    assert_eq!(session.state(), SetupState::Error);
    assert_eq!(session.primary_action(), Some(SetupAction::Retry));

    session.retry();
    session.receive_scan(Some(agents_scan(2)), Ok(summary(2, 2, 0)));
    adopt_first_batch(
        &mut session,
        Err(SetupError::ScanFailed("adoption failed".into())),
    );
    assert_eq!(session.state(), SetupState::Error);
    assert_eq!(session.primary_action(), Some(SetupAction::Retry));
}

#[test]
fn adoption_completion_keeps_diagnostics_internal() {
    let mut session = SetupSession::restored(false, false);
    session.receive_scan(Some(agents_scan(2)), Ok(summary(3, 2, 1)));
    let batch = session
        .begin_auto_adoption()
        .unwrap_or_else(|| panic!("automatic adoption should start"));
    assert_eq!(
        session.adoption_progress().map(|progress| progress.total),
        Some(2)
    );
    let ids = batch
        .iter()
        .map(|candidate| candidate.item.id.clone())
        .collect::<Vec<_>>();
    session.finish_auto_adoption_batch(session.current_adoption_batch(), &ids, Ok(adopted(1)));
    assert_eq!(session.state(), SetupState::Complete);
    assert!(session.adoption_progress().is_none());
    assert_eq!(session.summary().safe_to_add_count, 0);
    assert_eq!(session.summary().needs_review_count, 1);

    session.retry();
    assert_eq!(session.state(), SetupState::Scanning);
}

#[test]
fn automatic_adoption_is_idempotent_and_removes_review_work() {
    let item = DiscoveredResource {
        id: "repairable-skill".into(),
        name: "Repairable Skill".into(),
        slug: "repairable-skill".into(),
        // Suggested repair descriptions name the Harness that owns the source.
        description: format!(
            "Internal {} skill for Repairable Skill. Invoke explicitly.",
            runtime::harness_catalog::display_name(HarnessId::ClaudeCode)
        ),
        kind: ResourceKind::Skill,
        entrypoint_path: "SKILL.md".into(),
        fingerprint: "fingerprint".into(),
        status: DiscoveryStatus::New,
        files: Vec::new(),
        locations: Vec::new(),
        diagnostics: Vec::new(),
        linked_resource_id: None,
    };
    let candidate = DiscoveryCandidate {
        item: item.clone(),
        files: Vec::new().into(),
        metadata_repair: None,
        invocation_policy: domain::resource::InvocationPolicy::default(),
    };
    let scan = DiscoveryScan {
        report: DiscoveryReport {
            scanned_at: "2026-08-20T00:00:00Z".into(),
            items: vec![item],
            diagnostics: Vec::new(),
            excluded_surfaces: Vec::new(),
        },
        candidates: vec![candidate],
    };
    let mut session = SetupSession::restored(true, false);
    session.receive_scan(Some(scan), Ok(summary(1, 1, 0)));

    let adopted = session
        .begin_auto_adoption()
        .map(|candidates| candidates.len());
    assert_eq!(adopted, Some(1));
    assert!(session.begin_auto_adoption().is_none());

    session.finish_auto_adoption_batch(
        session.current_adoption_batch(),
        &["repairable-skill".into()],
        Ok(SetupAdoptionOutcome {
            remaining_review_count: 0,
            failed_candidates: Vec::new(),
        }),
    );

    assert_eq!(session.summary().needs_review_count, 0);
    assert_eq!(session.state(), SetupState::Complete);
    assert_eq!(
        session
            .scan
            .as_ref()
            .and_then(|scan| scan.candidates.first())
            .map(|candidate| candidate.item.status),
        Some(DiscoveryStatus::Adopted)
    );
    assert!(session.begin_auto_adoption().is_none());
}

#[test]
fn automatic_adoption_admits_one_bounded_batch_at_a_time() {
    for total in [25, 762] {
        let scan = agents_scan(total);
        let mut session = SetupSession::restored(false, false);
        session.receive_scan(Some(scan), Ok(summary(total, total, 0)));
        let mut completed = 0;
        while completed < total {
            let expected = (total - completed).min(512);
            let Some(batch) = session.begin_auto_adoption() else {
                panic!("next batch should start");
            };
            assert_eq!(
                batch.len() as u64,
                expected,
                "only one bounded batch may be submitted"
            );
            assert!(session.begin_auto_adoption().is_none());
            let ids = batch
                .iter()
                .map(|candidate| candidate.item.id.clone())
                .collect::<Vec<_>>();
            session.finish_auto_adoption_batch(
                session.current_adoption_batch(),
                &ids,
                Ok(SetupAdoptionOutcome {
                    remaining_review_count: 0,
                    failed_candidates: Vec::new(),
                }),
            );
            completed += expected;
            if completed < total {
                assert_eq!(session.state(), SetupState::Adopting);
                let Some(progress) = session.adoption_progress() else {
                    panic!("progress must persist between batches");
                };
                assert_eq!(progress.completed, completed);
                assert_eq!(progress.total, total);
            }
        }
        assert_eq!(session.state(), SetupState::Complete);
        assert!(session.begin_auto_adoption().is_none());
        let Some(scan) = session.scan.as_ref() else {
            panic!("scan should remain available");
        };
        assert!(
            scan.candidates
                .iter()
                .all(|candidate| candidate.item.status == DiscoveryStatus::Adopted)
        );
    }
}

#[test]
fn automatic_adoption_respects_verified_bundle_byte_budget() {
    let mut scan = agent_scan("first-agent");
    scan.candidates
        .extend(agent_scan("second-agent").candidates);
    scan.candidates.extend(agent_scan("third-agent").candidates);
    for (candidate, size) in scan.candidates.iter_mut().zip([
        AUTO_ADOPTION_BATCH_BYTES / 2,
        AUTO_ADOPTION_BATCH_BYTES / 2,
        1,
    ]) {
        candidate.item.files.push(domain::resource::ResourceFile {
            relative_path: candidate.item.entrypoint_path.clone(),
            digest: "verified-digest".into(),
            size,
            media_type: "text/markdown".into(),
            executable: false,
        });
    }
    let mut session = SetupSession::restored(false, false);
    session.receive_scan(Some(scan), Ok(summary(3, 3, 0)));
    let Some(batch) = session.begin_auto_adoption() else {
        panic!("batch should start");
    };
    assert_eq!(batch.len(), 2, "the exact byte boundary is admitted");
    let ids = batch
        .iter()
        .map(|candidate| candidate.item.id.clone())
        .collect::<Vec<_>>();
    session.finish_auto_adoption_batch(
        session.current_adoption_batch(),
        &ids,
        Ok(SetupAdoptionOutcome {
            remaining_review_count: 0,
            failed_candidates: Vec::new(),
        }),
    );
    let Some(remainder) = session.begin_auto_adoption() else {
        panic!("remaining copy should start");
    };
    assert_eq!(remainder.len(), 1);
    assert_eq!(remainder[0].item.id, "third-agent");
}

#[test]
fn automatic_adoption_admits_one_oversized_bundle_without_starvation() {
    let mut scan = agent_scan("large-agent");
    scan.candidates[0]
        .item
        .files
        .push(domain::resource::ResourceFile {
            relative_path: "large-agent.md".into(),
            digest: "verified-digest".into(),
            size: AUTO_ADOPTION_BATCH_BYTES + 1,
            media_type: "text/markdown".into(),
            executable: false,
        });
    scan.candidates.extend(agent_scan("next-agent").candidates);
    let mut session = SetupSession::restored(false, false);
    session.receive_scan(Some(scan), Ok(summary(2, 2, 0)));
    let Some(batch) = session.begin_auto_adoption() else {
        panic!("large bundle must start");
    };
    assert_eq!(batch.len(), 1);
    assert_eq!(batch[0].item.id, "large-agent");
    let ids = vec![batch[0].item.id.clone()];
    session.finish_auto_adoption_batch(
        session.current_adoption_batch(),
        &ids,
        Ok(SetupAdoptionOutcome {
            remaining_review_count: 0,
            failed_candidates: Vec::new(),
        }),
    );
    let Some(remainder) = session.begin_auto_adoption() else {
        panic!("next copy should start");
    };
    assert_eq!(remainder.len(), 1);
    assert_eq!(remainder[0].item.id, "next-agent");
}

#[test]
fn automatic_adoption_keeps_setup_open_until_all_batches_finish() {
    let mut first = agent_scan("first-agent");
    let second = agent_scan("second-agent");
    first.candidates.extend(second.candidates);
    first.report.items.extend(second.report.items);

    let mut session = SetupSession::restored(true, false);
    session.receive_scan(Some(first), Ok(summary(2, 2, 0)));
    let candidates = session
        .begin_auto_adoption()
        .unwrap_or_else(|| panic!("automatic adoption should start"));
    let candidate_ids = candidates
        .iter()
        .map(|candidate| candidate.item.id.clone())
        .collect::<Vec<_>>();

    session.finish_auto_adoption_batch(
        session.current_adoption_batch(),
        &candidate_ids[..1],
        Ok(SetupAdoptionOutcome {
            remaining_review_count: 0,
            failed_candidates: Vec::new(),
        }),
    );
    assert_eq!(session.state(), SetupState::Adopting);
    assert!(session.begin_auto_adoption().is_none());

    session.finish_auto_adoption_batch(
        session.current_adoption_batch(),
        &candidate_ids[1..],
        Ok(SetupAdoptionOutcome {
            remaining_review_count: 0,
            failed_candidates: Vec::new(),
        }),
    );
    assert_eq!(session.state(), SetupState::Complete);
}

#[test]
fn failed_automatic_adoption_waits_for_changed_source_or_explicit_retry() {
    let scan = agent_scan("invalid-agent");
    let mut session = SetupSession::restored(true, false);
    session.receive_scan(Some(scan.clone()), Ok(summary(1, 1, 0)));
    assert_eq!(
        session.begin_auto_adoption().map(|items| items.len()),
        Some(1)
    );
    session.finish_auto_adoption_batch(
        session.current_adoption_batch(),
        &["invalid-agent".into()],
        Ok(SetupAdoptionOutcome {
            remaining_review_count: 1,
            failed_candidates: vec![SetupAdoptionFailure {
                candidate_id: "invalid-agent".into(),
                reason: SetupAdoptionFailureReason::Rejected,
            }],
        }),
    );

    session.receive_scan(Some(scan.clone()), Ok(summary(1, 1, 0)));
    assert_eq!(session.summary().safe_to_add_count, 0);
    assert_eq!(session.summary().needs_review_count, 1);
    assert!(session.begin_auto_adoption().is_none());

    let mut changed_scan = scan.clone();
    changed_scan.candidates[0].item.fingerprint = "fingerprint-b".into();
    changed_scan.report.items[0] = changed_scan.candidates[0].item.clone();
    session.receive_scan(Some(changed_scan), Ok(summary(1, 1, 0)));
    assert_eq!(
        session.begin_auto_adoption().map(|items| items.len()),
        Some(1)
    );

    session.finish_auto_adoption_batch(
        session.current_adoption_batch(),
        &["invalid-agent".into()],
        Ok(SetupAdoptionOutcome {
            remaining_review_count: 1,
            failed_candidates: vec![SetupAdoptionFailure {
                candidate_id: "invalid-agent".into(),
                reason: SetupAdoptionFailureReason::Rejected,
            }],
        }),
    );
    session.retry();
    session.receive_scan(Some(scan), Ok(summary(1, 1, 0)));
    assert_eq!(
        session.begin_auto_adoption().map(|items| items.len()),
        Some(1)
    );
}

#[test]
fn adoption_failure_is_compared_with_the_attempted_source_revision() {
    let scan = agent_scan("changing-agent");
    let mut changed_scan = scan.clone();
    changed_scan.candidates[0].item.fingerprint = "fingerprint-b".into();
    changed_scan.report.items[0] = changed_scan.candidates[0].item.clone();
    let mut session = SetupSession::restored(true, false);
    session.receive_scan(Some(scan), Ok(summary(1, 1, 0)));
    assert_eq!(
        session.begin_auto_adoption().map(|items| items.len()),
        Some(1)
    );
    session.receive_scan(Some(changed_scan.clone()), Ok(summary(1, 1, 0)));
    session.finish_auto_adoption_batch(
        session.current_adoption_batch(),
        &["changing-agent".into()],
        Ok(SetupAdoptionOutcome {
            remaining_review_count: 1,
            failed_candidates: vec![SetupAdoptionFailure {
                candidate_id: "changing-agent".into(),
                reason: SetupAdoptionFailureReason::Rejected,
            }],
        }),
    );

    session.receive_scan(Some(changed_scan), Ok(summary(1, 1, 0)));
    assert_eq!(
        session.begin_auto_adoption().map(|items| items.len()),
        Some(1)
    );
}

#[test]
fn adoption_completion_preserves_unreadable_source_diagnostics() {
    for status in [DiscoveryStatus::Invalid, DiscoveryStatus::Blocked] {
        let scan = agent_scan("review-agent");
        let mut session = SetupSession::restored(true, false);
        session.receive_scan(Some(scan.clone()), Ok(summary(1, 1, 0)));
        assert!(session.begin_auto_adoption().is_some());

        let mut reviewed = scan;
        reviewed.candidates[0].item.status = status;
        reviewed.candidates[0].item.diagnostics = vec!["Requires review".into()];
        reviewed.report.items[0] = reviewed.candidates[0].item.clone();
        session.receive_scan(Some(reviewed), Ok(summary(1, 0, 1)));
        session.finish_auto_adoption_batch(
            session.current_adoption_batch(),
            &["review-agent".into()],
            Ok(SetupAdoptionOutcome {
                remaining_review_count: 0,
                failed_candidates: Vec::new(),
            }),
        );

        let candidate = candidate(&session, "review-agent");
        assert_eq!(candidate.item.status, status);
        assert_eq!(candidate.item.diagnostics, ["Requires review"]);
        assert_eq!(session.summary().needs_review_count, 1);
        assert_eq!(session.state(), SetupState::Complete);
    }
}

#[test]
fn failed_adoption_is_recorded_as_a_typed_reason_without_rewriting_source_diagnostics() {
    let mut scan = agent_scan("rejected-agent");
    scan.candidates[0].item.diagnostics = vec!["Source note".into()];
    scan.report.items[0] = scan.candidates[0].item.clone();
    let mut session = SetupSession::restored(true, false);
    session.receive_scan(Some(scan.clone()), Ok(summary(1, 1, 0)));
    assert!(session.begin_auto_adoption().is_some());
    session.finish_auto_adoption_batch(
        session.current_adoption_batch(),
        &["rejected-agent".to_owned()],
        Ok(SetupAdoptionOutcome {
            remaining_review_count: 1,
            failed_candidates: vec![SetupAdoptionFailure {
                candidate_id: "rejected-agent".into(),
                reason: SetupAdoptionFailureReason::BatchFailed,
            }],
        }),
    );
    assert_eq!(
        session.adoption_failure("rejected-agent"),
        Some(SetupAdoptionFailureReason::BatchFailed)
    );
    let rejected = candidate(&session, "rejected-agent");
    assert_eq!(rejected.item.status, DiscoveryStatus::Blocked);
    assert_eq!(rejected.item.diagnostics, ["Source note"]);

    // A rescan of the same revision keeps it aside, still without copy in its diagnostics.
    session.receive_scan(Some(scan), Ok(summary(1, 1, 0)));
    let rejected = candidate(&session, "rejected-agent");
    assert_eq!(rejected.item.status, DiscoveryStatus::Blocked);
    assert_eq!(rejected.item.diagnostics, ["Source note"]);
    assert!(session.begin_auto_adoption().is_none());
}

#[test]
fn shared_items_count_once_while_showing_every_tool() {
    let location = |harness| DiscoveryLocation {
        harness,
        scope: Scope::User,
        project_id: None,
        logical_path: format!("/{harness:?}/skills/seo"),
        real_path: "/shared/skills/seo".into(),
        relative_path: None,
        format: RepresentationFormat::AgentSkill,
        fingerprint: "same-bytes".into(),
        ownership: domain::resource::SourceOwnership::Uncommitted,
    };
    let report = DiscoveryReport {
        scanned_at: "2026-08-14T00:00:00Z".into(),
        items: vec![DiscoveredResource {
            id: "seo".into(),
            name: "seo".into(),
            slug: "seo".into(),
            description: "Review SEO".into(),
            kind: ResourceKind::Skill,
            entrypoint_path: "SKILL.md".into(),
            fingerprint: "same-bytes".into(),
            status: DiscoveryStatus::New,
            files: Vec::new(),
            locations: vec![location(HarnessId::ClaudeCode), location(HarnessId::Codex)],
            diagnostics: Vec::new(),
            linked_resource_id: None,
        }],
        diagnostics: Vec::new(),
        excluded_surfaces: Vec::new(),
    };

    let summary = SetupScanSummary::from_discovery_report(&report);
    assert_eq!(summary.found_count, 1);
    assert_eq!(summary.safe_to_add_count, 1);
    assert_eq!(summary.harnesses.len(), 2);
    assert!(
        summary
            .harnesses
            .iter()
            .all(|harness| harness.found_count == 1 && harness.safe_to_add_count == 1)
    );
}

#[test]
fn updated_items_are_safe_to_add_and_not_already_in_library() {
    let report = DiscoveryReport {
        scanned_at: "2026-08-20T00:00:00Z".into(),
        items: vec![DiscoveredResource {
            id: "updated-skill".into(),
            name: "Updated Skill".into(),
            slug: "updated-skill".into(),
            description: "An updated native skill".into(),
            kind: ResourceKind::Skill,
            entrypoint_path: "SKILL.md".into(),
            fingerprint: "updated".into(),
            status: DiscoveryStatus::Updated,
            files: Vec::new(),
            locations: vec![DiscoveryLocation {
                harness: HarnessId::Codex,
                scope: Scope::User,
                project_id: None,
                logical_path: "/.agents/skills/updated-skill".into(),
                real_path: "/.agents/skills/updated-skill".into(),
                relative_path: None,
                format: RepresentationFormat::AgentSkill,
                fingerprint: "updated".into(),
                ownership: domain::resource::SourceOwnership::Uncommitted,
            }],
            diagnostics: Vec::new(),
            linked_resource_id: Some("resource-updated".into()),
        }],
        diagnostics: Vec::new(),
        excluded_surfaces: Vec::new(),
    };

    let summary = SetupScanSummary::from_discovery_report(&report);
    assert_eq!(summary.safe_to_add_count, 1);
    assert_eq!(summary.already_in_library_count, 0);
    assert_eq!(summary.needs_review_count, 0);
    assert_eq!(summary.harnesses[0].safe_to_add_count, 1);
    assert_eq!(summary.harnesses[0].already_in_library_count, 0);
}

#[test]
fn the_sample_skill_is_the_first_added_skill_by_slug() {
    let mut session = SetupSession::restored(true, false);
    assert_eq!(session.sample_skill(), None);
    let mut scan = agents_scan(1);
    let template = scan.report.items[0].clone();
    let skill = |slug: &str, status| DiscoveredResource {
        slug: slug.into(),
        kind: ResourceKind::Skill,
        status,
        ..template.clone()
    };
    scan.report.items.push(skill("zeta", DiscoveryStatus::New));
    scan.report
        .items
        .push(skill("alpha", DiscoveryStatus::Invalid));
    scan.report
        .items
        .push(skill("review", DiscoveryStatus::Adopted));
    session.receive_scan(Some(scan), Ok(summary(4, 1, 1)));
    assert_eq!(
        session.sample_skill(),
        Some("review"),
        "an agent or a skill that needs review is never offered"
    );
}

/// Setup keeps file bytes only for copies it may still add: those already in the Library, set
/// aside, or just added drop theirs, and what Setup counts and shows stays the same.
#[test]
fn the_session_keeps_bytes_only_for_copies_it_may_still_add() {
    let mut scan = agents_scan(4);
    let statuses = [
        DiscoveryStatus::New,
        DiscoveryStatus::Adopted,
        DiscoveryStatus::Superseded,
        DiscoveryStatus::Invalid,
    ];
    for ((candidate, item), status) in scan
        .candidates
        .iter_mut()
        .zip(&mut scan.report.items)
        .zip(statuses)
    {
        candidate.item.status = status;
        item.status = status;
        candidate.files = vec![domain::discovery::DiscoveryFile {
            manifest: domain::resource::ResourceFile {
                relative_path: candidate.item.entrypoint_path.clone(),
                digest: "verified-digest".into(),
                size: 5,
                media_type: "text/markdown".into(),
                executable: false,
            },
            content: b"agent".to_vec(),
        }]
        .into();
    }
    let report = scan.report.clone();
    let mut session = SetupSession::restored(false, false);
    session.receive_scan(Some(scan), Ok(summary(4, 1, 1)));
    let held = |session: &SetupSession, id: &str| candidate(session, id).files.len();
    assert_eq!(
        held(&session, "agent-0"),
        1,
        "a copy to add keeps its bytes"
    );
    for id in ["agent-1", "agent-2", "agent-3"] {
        assert_eq!(
            held(&session, id),
            0,
            "{id} is never added, so its bytes go"
        );
    }
    assert_eq!(session.summary(), &summary(4, 1, 1));
    assert_eq!(session.scan().map(|scan| &scan.report), Some(&report));
    assert_eq!(session.sample_skill(), None);

    adopt_first_batch(&mut session, Ok(adopted(1)));
    assert_eq!(
        held(&session, "agent-0"),
        0,
        "an added copy drops its bytes"
    );
    assert_eq!(
        candidate(&session, "agent-0").item.status,
        DiscoveryStatus::Adopted
    );
    assert_eq!(session.state(), SetupState::Complete);
}
