//! Tests for `version_history.rs`.

use super::*;
use chrono::TimeZone as _;
use domain::resource::{InvocationPolicy, ResourceKind};
use gpui::{TestAppContext, VisualTestContext, WindowOptions};
use std::collections::BTreeMap;

fn revision(id: &str) -> RevisionId {
    desktop_app::test_id(id.to_owned())
}

#[test]
fn origin_labels_name_what_a_version_came_from_without_paths_or_identities() {
    let known = revision("sha256:known");
    let adopted = revision("sha256:adopted");
    let date = |id: &RevisionId| {
        if *id == known {
            Some(("Nov 12".to_owned(), false))
        } else if *id == adopted {
            Some(("Nov 10".to_owned(), true))
        } else {
            None
        }
    };
    let label =
        |origin: Option<RevisionOrigin>| revision_origin_label(origin.as_ref(), false, &[], date);

    // A later adopted version from a folder no listed Harness reads.
    assert_eq!(
        label(Some(RevisionOrigin::AdoptedFromSource {
            path: "/Users/ada/.claude/skills/review".into(),
        })),
        "Changed outside Kitling"
    );
    // A restored version is named by its source version's date when that version is listed,
    // and by where that version came from: the person's own, or one added from outside.
    assert_eq!(
        label(Some(RevisionOrigin::Restored {
            from_revision_id: known.clone(),
        })),
        "Restored your version from Nov 12"
    );
    assert_eq!(
        label(Some(RevisionOrigin::Restored {
            from_revision_id: adopted.clone(),
        })),
        "Restored the version added from outside Kitling on Nov 10"
    );
    assert_eq!(
        label(Some(RevisionOrigin::Restored {
            from_revision_id: revision("sha256:0123456789abcdef"),
        })),
        "Restored an earlier version"
    );
    assert_eq!(
        label(Some(RevisionOrigin::ReceivedFromSync {
            library: "Team Library".into(),
        })),
        "Received from Team Library"
    );
}

/// An upstream install reads like an adopted first version, and an update like a received one,
/// both named by the source's owner/repository.
#[test]
fn upstream_versions_name_their_source() {
    let origin = RevisionOrigin::ReceivedFromUpstream {
        source: "acme/skills".into(),
        commit: "a".repeat(40),
    };
    let label = |first| revision_origin_label(Some(&origin), first, &[], |_| None);
    assert_eq!(label(true), "Added from acme/skills");
    assert_eq!(label(false), "Received from acme/skills");
}

/// An agent's version names the agent in plain words, by the name its client reports.
#[test]
fn agent_versions_name_the_agent() {
    let label = |agent: &str, first| {
        revision_origin_label(
            Some(&RevisionOrigin::ChangedByAgent {
                agent: agent.into(),
            }),
            first,
            &[],
            |_| None,
        )
    };
    assert_eq!(label("claude-code", false), "Changed by Claude");
    assert_eq!(label("claude-ai", false), "Changed by Claude");
    assert_eq!(label("codex-mcp-client", false), "Changed by Codex");
    assert_eq!(label("claude-code", true), "Added by Claude");
    assert_eq!(label("mcp", false), "Changed by an agent");
    assert_eq!(label("my-helper", false), "Changed by My helper");
}

/// An agent's unpublished attempt says the agent tried it (history reads a published attempt
/// as its change, so this label is only ever an attempt's).
#[test]
fn an_unpublished_attempt_says_the_agent_tried_it() {
    let label = |agent: &str| {
        revision_origin_label(
            Some(&RevisionOrigin::TriedByAgent {
                agent: agent.into(),
            }),
            false,
            &[],
            |_| None,
        )
    };
    assert_eq!(label("claude-code"), "Tried by Claude");
    assert_eq!(label("mcp"), "Tried by an agent");
}

/// One native source of `harness` at `path`.
fn source(harness: domain::harness::HarnessId, path: &str) -> domain::resource::NativeSourceRef {
    domain::resource::NativeSourceRef {
        id: format!("source-{harness:?}"),
        harness,
        scope: domain::resource::Scope::User,
        project_id: None,
        logical_path: path.into(),
        real_path: path.into(),
        format: domain::resource::RepresentationFormat::AgentSkill,
        adopted_digest: "bundle".into(),
        delivered_bundle_digest: None,
        status: domain::resource::SourceStatus::InSync,
        ownership: domain::resource::SourceOwnership::Uncommitted,
        approved_digest: None,
        observed_digest: None,
    }
}

/// A first version is added; a later one is changed. Either names the Harness only when exactly
/// one Harness reads the folder it came from.
#[test]
fn adopted_versions_are_added_first_then_changed_naming_a_lone_harness() {
    use domain::harness::HarnessId::{ClaudeCode, Codex, Cursor};
    let no_date = |_: &RevisionId| None;
    let adopted = |path: &str| RevisionOrigin::AdoptedFromSource { path: path.into() };
    let claude = [source(ClaudeCode, "/Users/ada/.claude/skills/review")];
    let shared = [
        source(Codex, "/Users/ada/.agents/skills/imagegen"),
        source(Cursor, "/Users/ada/.agents/skills/imagegen"),
    ];
    // Origins hold portable paths; an import holds only its file name.
    let claude_path = adopted("~/.claude/skills/review/SKILL.md");
    let shared_path = adopted("~/.agents/skills/imagegen");
    let imported = adopted("review.md");
    let label = |origin: &RevisionOrigin, first: bool, sources: &[_]| {
        revision_origin_label(Some(origin), first, sources, no_date)
    };

    assert_eq!(label(&claude_path, true, &claude), "Added from Claude Code");
    assert_eq!(
        label(&shared_path, true, &shared),
        "Added from outside Kitling"
    );
    assert_eq!(
        label(&imported, true, &claude),
        "Added from outside Kitling"
    );
    assert_eq!(
        label(&claude_path, false, &claude),
        "Changed in Claude Code"
    );
    assert_eq!(
        label(&shared_path, false, &shared),
        "Changed outside Kitling"
    );
    assert_eq!(label(&imported, false, &claude), "Changed outside Kitling");
    // Versions written before origins were portable hold absolute paths and read the same.
    assert_eq!(
        label(
            &adopted("/Users/ada/.claude/skills/review/SKILL.md"),
            false,
            &claude
        ),
        "Changed in Claude Code"
    );
    assert_eq!(
        label(
            &adopted("/Users/ada/.agents/skills/imagegen"),
            true,
            &shared
        ),
        "Added from outside Kitling"
    );
    assert_eq!(
        label(&adopted("/Users/ada/Downloads/review.md"), true, &claude),
        "Added from outside Kitling"
    );
    // Only adopted versions read their folder; others keep their own labels.
    assert_eq!(
        revision_origin_label(
            Some(&RevisionOrigin::EditedInKitling),
            true,
            &claude,
            no_date
        ),
        "Edited in Kitling"
    );
}

/// A restored version names the day of the version it brought back, never a relative time.
#[test]
fn restored_versions_name_the_day_they_came_from() {
    let now = Local
        .with_ymd_and_hms(2026, 11, 18, 10, 0, 0)
        .single()
        .unwrap_or_else(|| panic!("a valid local time"));
    let earlier = Local
        .with_ymd_and_hms(2026, 11, 12, 9, 5, 0)
        .single()
        .unwrap_or_else(|| panic!("a valid local time"));
    let last_year = Local
        .with_ymd_and_hms(2025, 9, 12, 9, 5, 0)
        .single()
        .unwrap_or_else(|| panic!("a valid local time"));
    assert_eq!(version_day_label(&earlier.to_rfc3339(), now), "Nov 12");
    assert_eq!(version_day_label(&now.to_rfc3339(), now), "today");
    assert_eq!(
        version_day_label(&last_year.to_rfc3339(), now),
        "Sep 12, 2025"
    );
}

#[test]
fn version_dates_read_relative_to_now() {
    let now = Local
        .with_ymd_and_hms(2026, 10, 2, 15, 0, 0)
        .single()
        .unwrap_or_else(|| panic!("a valid local time"));
    let at = |minutes_before: i64| (now - chrono::Duration::minutes(minutes_before)).to_rfc3339();
    assert_eq!(version_date_label(&at(0), now), "just now");
    assert_eq!(version_date_label(&at(4), now), "4m ago");
    assert_eq!(version_date_label(&at(180), now), "3h ago");
    assert_eq!(version_date_label(&at(24 * 60), now), "yesterday");
    let earlier = Local
        .with_ymd_and_hms(2026, 9, 12, 9, 0, 0)
        .single()
        .unwrap_or_else(|| panic!("a valid local time"));
    assert_eq!(version_date_label(&earlier.to_rfc3339(), now), "Sep 12");
    let last_year = Local
        .with_ymd_and_hms(2025, 9, 12, 9, 0, 0)
        .single()
        .unwrap_or_else(|| panic!("a valid local time"));
    assert_eq!(
        version_date_label(&last_year.to_rfc3339(), now),
        "Sep 12, 2025"
    );
}

#[test]
fn versions_are_labelled_dated_and_mark_the_head() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let authoring = storage::authoring::ResourceAuthoring::default();
    let resource = authoring.create_resource(
        root.path(),
        domain::inputs::CreateResourceInput {
            name: "History".into(),
            description: "First".into(),
            kind: ResourceKind::Skill,
            content: "# First".into(),
            tags: vec!["one".into()],
            invocation_policy: InvocationPolicy::default(),
        },
    )?;
    let mut store = storage::library_store::LibraryStore::open(root.path())?;
    let first = store
        .resource_head(&resource.id)?
        .ok_or("created Resource has no head")?
        .revision_id;
    authoring.update_resource(
        root.path(),
        domain::inputs::UpdateResourceInput {
            id: resource.id.clone(),
            name: "History".into(),
            description: "Second".into(),
            content: "# Second".into(),
            tags: Vec::new(),
            invocation_policy: InvocationPolicy::default(),
        },
        &domain::lineage::Precondition::Head(first.clone()),
    )?;
    let revisions = store.resource_revisions(resource.id.as_str(), 32)?;

    let items = project_version_history(&revisions, &[], &BTreeMap::new(), Local::now());
    assert_eq!(items.len(), 2);
    assert!(items[0].is_current);
    assert!(!items[1].is_current);
    assert_eq!(items[1].revision_id, first);
    for item in &items {
        assert_eq!(item.label, "Edited in Kitling");
        assert_eq!(item.when, "just now");
    }
    assert_eq!(
        version_accessible_name(&items[0]),
        "Edited in Kitling, just now, current version"
    );
    assert_eq!(
        version_accessible_name(&items[1]),
        "Edited in Kitling, just now"
    );
    Ok(())
}

#[test]
fn only_a_stale_head_restore_failure_is_retryable() {
    let resource_id: ResourceId = desktop_app::test_id("resource:history");
    let revision_id = revision("sha256:old");
    let copy = |error: RestoreRevisionError| {
        restore_error_message(&LibraryMutationError::restore_rejected(error))
    };
    assert_eq!(
        copy(RestoreRevisionError::StaleHead {
            resource_id: resource_id.clone(),
            expected: revision("sha256:seen"),
            actual: revision("sha256:moved"),
        }),
        (RESTORE_STALE, true)
    );
    assert_eq!(
        copy(RestoreRevisionError::DraftPending {
            resource_id: resource_id.clone(),
        }),
        (RESTORE_DRAFT_PENDING, false)
    );
    assert_eq!(
        copy(RestoreRevisionError::ContentUnavailable {
            revision_id: revision_id.clone(),
        }),
        (RESTORE_CONTENT_UNAVAILABLE, false)
    );
    // Failures the person cannot act on share one generic message.
    for error in [
        RestoreRevisionError::RevisionNotFound {
            revision_id: revision_id.clone(),
        },
        RestoreRevisionError::WrongResource {
            resource_id,
            revision_id: revision_id.clone(),
        },
        RestoreRevisionError::AlreadyCurrent {
            revision_id: revision_id.clone(),
        },
        RestoreRevisionError::KindChanged { revision_id },
    ] {
        assert_eq!(copy(error), (RESTORE_FAILED, false));
    }
    assert_eq!(
        restore_error_message(&LibraryMutationError::outcome_unknown("disk full")),
        (RESTORE_FAILED, false)
    );
}

#[test]
fn diff_lines_carry_a_visible_marker() {
    assert_eq!(diff_line_text(&ChangedLine::Added("new".into())), "+ new");
    assert_eq!(diff_line_text(&ChangedLine::Removed("old".into())), "− old");
    assert_eq!(
        diff_line_text(&ChangedLine::Unchanged("same".into())),
        "  same"
    );
    assert_eq!(
        diff_line_text(&ChangedLine::Skipped(1)),
        "⋯ 1 unchanged line"
    );
    assert_eq!(
        diff_line_text(&ChangedLine::Skipped(4)),
        "⋯ 4 unchanged lines"
    );
}

/// An open version with nothing changed.
fn no_changes() -> DiffRows {
    DiffRows::build(
        &RevisionChanges {
            resource_id: ResourceId::try_new("review").unwrap_or_else(|error| panic!("{error}")),
            revision_id: None,
            base: None,
            description: None,
            files: Vec::new(),
        },
        &[],
    )
}

fn changed_file(
    presence: FilePresence,
    content: ContentChanges,
    executable_change: ExecutableChange,
    runs_code: bool,
) -> FileChanges {
    FileChanges {
        path: "scripts/check.sh".to_owned(),
        presence,
        executable: false,
        executable_change,
        runs_code,
        content,
    }
}

/// Each file says in words what the version did to it (L5): its +/− line counts, new or
/// removed, a binary file changed, whether it became a program or brings code that runs, and
/// that its permissions are not allowed yet. The words never rely on colour.
#[test]
fn file_summaries_say_what_changed_in_words() {
    use engine::revision_changes::TextChanges;
    let text = |added, removed| {
        ContentChanges::Text(TextChanges {
            added,
            removed,
            ..TextChanges::default()
        })
    };
    let summary = |presence, content, exec, runs, not_allowed| {
        file_change_summary(&changed_file(presence, content, exec, runs), not_allowed)
    };
    let unchanged = ExecutableChange::Unchanged;
    assert_eq!(
        summary(FilePresence::Kept, text(3, 1), unchanged, false, false),
        "+3 −1"
    );
    assert_eq!(
        summary(FilePresence::Added, text(2, 0), unchanged, true, true),
        "new · runs code · not allowed yet"
    );
    assert_eq!(
        summary(FilePresence::Added, text(2, 0), unchanged, false, false),
        "new"
    );
    assert_eq!(
        summary(FilePresence::Removed, text(0, 2), unchanged, false, false),
        "removed"
    );
    assert_eq!(
        summary(
            FilePresence::Kept,
            ContentChanges::Binary,
            unchanged,
            false,
            false
        ),
        "changed"
    );
    assert_eq!(
        summary(
            FilePresence::Kept,
            ContentChanges::Same,
            ExecutableChange::Became,
            true,
            false
        ),
        "now runs as a program"
    );
    assert_eq!(
        summary(
            FilePresence::Kept,
            ContentChanges::Same,
            ExecutableChange::NoLonger,
            false,
            false
        ),
        "no longer runs as a program"
    );
    assert_eq!(
        binary_file_line("assets/image.png", FilePresence::Kept),
        "image.png changed"
    );
    assert_eq!(
        same_text_line(ExecutableChange::Became),
        "Its text is the same; it now runs as a program."
    );
}

/// A version of an agent or command whose entrypoint sits at another path is in another format
/// (a Replace across formats made it so), so it can't be used in place of the current one; a
/// skill's folder is its format, so any version of a skill can.
#[test]
fn a_version_in_another_format_cannot_be_used() {
    assert_eq!(
        version_use(ResourceKind::Command, "search.md", "search.md"),
        VersionUse::Available
    );
    assert_eq!(
        version_use(ResourceKind::Agent, "reviewer.md", "reviewer.toml"),
        VersionUse::OtherFormat
    );
    assert_eq!(
        version_use(ResourceKind::Skill, "SKILL.md", "skill.md"),
        VersionUse::Available
    );
}

#[gpui::test]
#[expect(
    clippy::needless_pass_by_ref_mut,
    reason = "`#[gpui::test]` passes its context by mutable reference"
)]
fn an_expanded_version_in_another_format_is_marked_unusable(cx: &mut TestAppContext) {
    let (history, mut cx) = history_window(cx);
    cx.update(|_, cx| {
        history.update(cx, |history, _| {
            let mut other = item("sha256:old", false);
            other.use_state = VersionUse::OtherFormat;
            let selected = open_with(history, None, vec![item("sha256:head", true), other]);
            assert_eq!(selected, Some(revision("sha256:old")));
            let request = history
                .begin_selection(revision("sha256:old"))
                .unwrap_or_else(|| panic!("an earlier version is compared"));
            assert!(history.complete_diff_request(&request, Ok(Some(no_changes()))));
            assert_eq!(
                history.selected_item().map(|item| item.use_state),
                Some(VersionUse::OtherFormat)
            );
        });
    });
}

fn item(id: &str, is_current: bool) -> VersionHistoryItem {
    VersionHistoryItem {
        revision_id: revision(id),
        label: "Edited in Kitling".into(),
        when: "4m ago".into(),
        is_current,
        description: format!("{id} description"),
        use_state: VersionUse::Available,
        attempt: None,
    }
}

/// An attempt `agent` tried on `parent`, with `verdict`.
fn attempt(id: &str, parent: &str, verdict: Option<ChangeVerdict>) -> VersionHistoryItem {
    VersionHistoryItem {
        label: "Tried 4m ago".into(),
        when: verdict.map_or_default(verdict_words).to_owned(),
        attempt: Some(Attempt {
            parent: revision(parent),
            agent: "Claude".into(),
            verdict,
        }),
        ..item(id, false)
    }
}

/// A run's comparison with `baseline`: `verdict`, and `scores` (before, after) when graded.
fn comparison(
    verdict: ChangeVerdict,
    baseline: &RevisionId,
    scores: Option<(u32, u32)>,
) -> engine::eval_overview::RunComparison {
    engine::eval_overview::RunComparison {
        verdict,
        baseline: baseline.clone(),
        scores,
    }
}

/// A published agent change reads with its eval result against the version before it: the
/// verdict and both scores, the verdict alone when unscored, nothing when no run compared them.
#[test]
fn an_agent_change_reads_with_its_eval_result() {
    let before = revision("sha256:before");
    assert_eq!(
        agent_change_label(
            "Changed by Claude".to_owned(),
            Some(&comparison(ChangeVerdict::Better, &before, Some((86, 93))))
        ),
        "Changed by Claude · Better on evals (86 → 93)"
    );
    assert_eq!(
        agent_change_label(
            "Changed by Claude".to_owned(),
            Some(&comparison(ChangeVerdict::Same, &before, None))
        ),
        "Changed by Claude · Same on evals"
    );
    assert_eq!(
        agent_change_label("Changed by Claude".to_owned(), None),
        "Changed by Claude"
    );
    // Read aloud, the scores say "to" rather than the arrow's name.
    let changed = VersionHistoryItem {
        label: "Changed by Claude · Better on evals (86 → 93)".into(),
        ..item("sha256:head", true)
    };
    assert_eq!(
        version_accessible_name(&changed),
        "Changed by Claude · Better on evals (86 to 93), 4m ago, current version"
    );
}

/// Read from the Library: a published attempt reads as the agent's change with the result of
/// the run that compared it with the version before it; a run against another version, or none,
/// leaves just "Changed by Claude".
#[test]
fn a_published_attempt_reads_with_its_comparison_to_the_version_before()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let authoring = storage::authoring::ResourceAuthoring::default();
    let resource = authoring.create_resource(
        root.path(),
        domain::inputs::CreateResourceInput {
            name: "History".into(),
            description: "First".into(),
            kind: ResourceKind::Skill,
            content: "# First".into(),
            tags: Vec::new(),
            invocation_policy: InvocationPolicy::default(),
        },
    )?;
    let mut store = storage::library_store::LibraryStore::open(root.path())?;
    let first = store
        .resource_head(&resource.id)?
        .map(|head| head.revision_id)
        .ok_or("the Resource has no head")?;
    let tried = authoring.save_attempt(
        root.path(),
        domain::inputs::UpdateResourceInput {
            id: resource.id.clone(),
            name: "History".into(),
            description: "First".into(),
            content: "# Better".into(),
            tags: Vec::new(),
            invocation_policy: InvocationPolicy::default(),
        },
        &domain::lineage::Precondition::Head(first.clone()),
        "agent:claude-code",
    )?;
    authoring.publish_attempt(
        root.path(),
        &desktop_app::test_id(resource.id.clone()),
        tried.revision_id(),
        &domain::lineage::Precondition::Head(first.clone()),
    )?;
    let revisions = store.resource_revisions_including_unpublished(resource.id.as_str(), 32)?;
    let label = |comparisons: &BTreeMap<RevisionId, engine::eval_overview::RunComparison>| {
        project_version_history(&revisions, &[], comparisons, Local::now())
            .into_iter()
            .find(|item| item.is_current)
            .map(|item| item.label)
    };
    let compared = |baseline: &RevisionId| {
        BTreeMap::from([(
            tried.revision_id().clone(),
            comparison(ChangeVerdict::Better, baseline, Some((86, 93))),
        )])
    };
    assert_eq!(
        label(&compared(&first)).as_deref(),
        Some("Changed by Claude · Better on evals (86 → 93)")
    );
    assert_eq!(
        label(&compared(&revision("sha256:other"))).as_deref(),
        Some("Changed by Claude")
    );
    assert_eq!(
        label(&BTreeMap::new()).as_deref(),
        Some("Changed by Claude")
    );
    Ok(())
}

/// A window holding a version history bound to an unattached Library session.
fn history_window(cx: &TestAppContext) -> (Entity<VersionHistory>, VisualTestContext) {
    cx.update(crate::verify::mount::init);
    let slot = std::rc::Rc::new(std::cell::RefCell::new(None));
    let history = std::rc::Rc::clone(&slot);
    let window = cx.update(|cx| {
        cx.open_window(WindowOptions::default(), move |window, cx| {
            let library = LibrarySessionController::unattached(window, cx);
            let entity = cx.new(|cx| VersionHistory::new(library, cx));
            *history.borrow_mut() = Some(entity.clone());
            entity
        })
        .unwrap_or_else(|error| panic!("test window should open: {error}"))
    });
    let history = slot
        .borrow_mut()
        .take()
        .unwrap_or_else(|| panic!("the window builds its history"));
    (history, VisualTestContext::from_window(window.into(), cx))
}

/// Opens `resource:history` and lists `items`; returns the version selected by default.
fn open_with(
    history: &mut VersionHistory,
    select: Option<&str>,
    items: Vec<VersionHistoryItem>,
) -> Option<RevisionId> {
    history.begin_open(
        desktop_app::test_id("resource:history"),
        select.map(revision),
    );
    let request = history
        .begin_list_request()
        .unwrap_or_else(|| panic!("an open history loads its list"));
    history.complete_list_request(&request, VersionListState::Loaded(items.into()))
}

#[gpui::test]
#[expect(
    clippy::needless_pass_by_ref_mut,
    reason = "`#[gpui::test]` passes its context by mutable reference"
)]
fn the_newest_earlier_version_opens_and_each_shows_what_it_changed(cx: &mut TestAppContext) {
    let (history, mut cx) = history_window(cx);
    cx.update(|_, cx| {
        history.update(cx, |history, _| {
            let selected = open_with(
                history,
                None,
                vec![
                    item("sha256:head", true),
                    item("sha256:old", false),
                    item("sha256:older", false),
                ],
            );
            assert_eq!(selected, Some(revision("sha256:old")));

            // A superseded comparison is ignored.
            let superseded = history
                .begin_selection(revision("sha256:older"))
                .unwrap_or_else(|| panic!("a version is compared"));
            let request = history
                .begin_selection(revision("sha256:old"))
                .unwrap_or_else(|| panic!("a version is compared"));
            // What it changed: the version with the one before it.
            assert_eq!(
                request.subject,
                DiffSubject::Version(revision("sha256:old"))
            );
            assert_eq!(history.diff(), &VersionDiffState::Loading);
            assert!(!history.complete_diff_request(&superseded, Ok(Some(no_changes()))));
            assert!(history.complete_diff_request(&request, Ok(Some(no_changes()))));
            assert_eq!(history.selected_index(), Some(1));
            assert_eq!(history.diff(), &VersionDiffState::Loaded);

            // The current version expands too: what the last change did.
            let current = history
                .begin_selection(revision("sha256:head"))
                .unwrap_or_else(|| panic!("the current version is compared"));
            assert_eq!(
                current.subject,
                DiffSubject::Version(revision("sha256:head"))
            );
            assert_eq!(history.selected_index(), Some(0));
            assert_eq!(
                history.begin_restore(),
                Err(RESTORE_FAILED),
                "nothing to use"
            );
        });
    });
}

#[gpui::test]
#[expect(
    clippy::needless_pass_by_ref_mut,
    reason = "`#[gpui::test]` passes its context by mutable reference"
)]
fn a_requested_version_is_expanded_and_a_lone_version_expands_nothing(cx: &mut TestAppContext) {
    let (history, mut cx) = history_window(cx);
    cx.update(|_, cx| {
        history.update(cx, |history, _| {
            let selected = open_with(
                history,
                Some("sha256:older"),
                vec![
                    item("sha256:head", true),
                    item("sha256:old", false),
                    item("sha256:older", false),
                ],
            );
            assert_eq!(selected, Some(revision("sha256:older")));

            let selected = open_with(history, None, vec![item("sha256:only", true)]);
            assert_eq!(selected, None);
            assert_eq!(history.selected_index(), None);
            assert_eq!(history.diff(), &VersionDiffState::Idle);
        });
    });
}

/// See changes on a waiting update opens the history with the update's row expanded: it is
/// compared with the current version, and no update left to show says so.
#[gpui::test]
#[expect(
    clippy::needless_pass_by_ref_mut,
    reason = "`#[gpui::test]` passes its context by mutable reference"
)]
fn a_waiting_update_opens_compared_with_the_current_version(cx: &mut TestAppContext) {
    let (history, mut cx) = history_window(cx);
    cx.update(|_, cx| {
        history.update(cx, |history, _| {
            history.begin_open(desktop_app::test_id("resource:history"), None);
            history.waiting = true;
            let request = history
                .begin_list_request()
                .unwrap_or_else(|| panic!("the history is open"));
            let list = VersionListState::Loaded(
                vec![item("sha256:head", true), item("sha256:old", false)].into(),
            );
            assert_eq!(
                history.complete_list_request(&request, list),
                None,
                "the waiting row expands, not a version"
            );
            let waiting = history
                .begin_waiting_selection()
                .unwrap_or_else(|| panic!("the waiting update is compared"));
            assert_eq!(
                waiting.subject,
                DiffSubject::WaitingUpdate {
                    head: revision("sha256:head")
                }
            );
            assert!(history.waiting_update_open());
            assert_eq!(history.selected_index(), None);
            assert!(history.complete_diff_request(&waiting, Ok(None)));
            assert_eq!(history.diff(), &VersionDiffState::NothingWaiting);
            assert_eq!(
                history.begin_restore(),
                Err(RESTORE_FAILED),
                "nothing to use"
            );
        });
    });
}

/// Enter, Space, or a click on an expanded version collapses it again.
#[gpui::test]
#[expect(
    clippy::needless_pass_by_ref_mut,
    reason = "`#[gpui::test]` passes its context by mutable reference"
)]
fn toggling_an_expanded_version_collapses_it(cx: &mut TestAppContext) {
    let (history, mut cx) = history_window(cx);
    cx.update(|_, cx| {
        history.update(cx, |history, cx| {
            open_with(
                history,
                None,
                vec![item("sha256:head", true), item("sha256:old", false)],
            );
            history.toggle_version(revision("sha256:old"), cx);
            assert_eq!(history.selected_index(), Some(1));
            history.toggle_all_changes(cx);
            assert!(history.shows_all_changes());
            history.toggle_version(revision("sha256:old"), cx);
            assert_eq!(history.selected_index(), None);
            assert!(!history.shows_all_changes(), "collapsing resets Show all");
            history.toggle_version(revision("sha256:head"), cx);
            assert_eq!(
                history.selected_index(),
                Some(0),
                "the current version opens to what it changed"
            );
        });
    });
}

/// After Use this version the list reloads with nothing expanded, and keyboard focus goes to the
/// row of the version that was used, since its Use this version button is gone.
#[gpui::test]
#[expect(
    clippy::needless_pass_by_ref_mut,
    reason = "`#[gpui::test]` passes its context by mutable reference"
)]
fn after_use_this_version_focus_goes_to_the_used_version(cx: &mut TestAppContext) {
    let (history, mut cx) = history_window(cx);
    cx.update(|_, cx| {
        history.update(cx, |history, _| {
            open_with(
                history,
                None,
                vec![item("sha256:head", true), item("sha256:old", false)],
            );
            let _ = history.begin_selection(revision("sha256:old"));
            let request = history
                .begin_restore()
                .unwrap_or_else(|error| panic!("restore should start: {error}"));
            history.restore_committed(&request);
            assert!(!history.restore_pending());
            let list = history
                .begin_list_request()
                .unwrap_or_else(|| panic!("an open history loads its list"));
            let selected = history.complete_list_request(
                &list,
                VersionListState::Loaded(Rc::from([
                    item("sha256:restored", true),
                    item("sha256:head", false),
                    item("sha256:old", false),
                ])),
            );
            assert_eq!(selected, None, "nothing expands after a restore");
            assert_eq!(
                history.focus_row,
                Some(FocusRow::Version(revision("sha256:old")))
            );
        });
    });
}

#[gpui::test]
#[allow(clippy::needless_pass_by_ref_mut)] // `#[gpui::test]` context.
fn use_this_version_restores_against_the_listed_head_until_the_history_closes(
    cx: &mut TestAppContext,
) {
    let (history, mut cx) = history_window(cx);
    cx.update(|_, cx| {
        history.update(cx, |history, cx| {
            open_with(
                history,
                None,
                vec![item("sha256:head", true), item("sha256:old", false)],
            );
            let _ = history.begin_selection(revision("sha256:old"));
            let request = history
                .begin_restore()
                .unwrap_or_else(|error| panic!("restore should start: {error}"));
            assert_eq!(
                request.mutation(),
                LibraryMutation::RestoreRevision {
                    resource_id: desktop_app::test_id("resource:history"),
                    revision_id: revision("sha256:old"),
                    expected_head_revision_id: revision("sha256:head"),
                }
            );
            // While pending, a second restore and a new selection are refused.
            assert!(history.begin_restore().is_err());
            assert_eq!(history.begin_selection(revision("sha256:head")), None);
            assert!(history.fail_restore(&request, RESTORE_STALE, true));
            assert_eq!(
                history.restore_state(),
                &RestoreState::Failed {
                    message: RESTORE_STALE.into(),
                    stale: true,
                }
            );

            // Only the latest list load completes.
            let superseded = history
                .begin_list_request()
                .unwrap_or_else(|| panic!("an open history loads its list"));
            let latest = history
                .begin_list_request()
                .unwrap_or_else(|| panic!("an open history loads its list"));
            assert_eq!(
                history.complete_list_request(&superseded, VersionListState::Loaded(Rc::from([]))),
                None
            );
            assert_eq!(history.list(), &VersionListState::Loading);
            assert_eq!(
                history.complete_list_request(
                    &latest,
                    VersionListState::Loaded(Rc::from([
                        item("sha256:head", true),
                        item("sha256:old", false)
                    ])),
                ),
                Some(revision("sha256:old"))
            );
            assert_eq!(
                history.restore_state(),
                &RestoreState::Idle,
                "a reload clears a failure"
            );

            // Closing drops the opening's work: its list and restore can no longer complete.
            let _ = history.begin_selection(revision("sha256:old"));
            let restore = history
                .begin_restore()
                .unwrap_or_else(|error| panic!("restore should start: {error}"));
            let list = history
                .begin_list_request()
                .unwrap_or_else(|| panic!("an open history loads its list"));
            history.close(cx);
            assert!(!history.is_open());
            assert_eq!(
                history.complete_list_request(&list, VersionListState::Loaded(Rc::from([]))),
                None
            );
            assert!(!history.fail_restore(&restore, "late", false));
        });
    });
}

/// The group's words: how many versions the agent tried and the best verdict, left out when
/// none was evaluated.
#[test]
fn an_attempt_group_says_how_many_were_tried_and_the_best_verdict() {
    use ChangeVerdict::{Better, Same, TooClose, Worse};
    assert_eq!(
        attempts_summary("Claude", &[None]),
        "Claude tried 1 version"
    );
    assert_eq!(
        attempts_summary("Claude", &[Some(Worse)]),
        "Claude tried 1 version · Worse on evals"
    );
    assert_eq!(
        attempts_summary("Claude", &[None, None, None, None]),
        "Claude tried 4 versions"
    );
    assert_eq!(
        attempts_summary("Claude", &[Some(Worse), None, Some(Better), Some(TooClose)]),
        "Claude tried 4 versions · best: Better on evals"
    );
    assert_eq!(
        attempts_summary("Codex", &[Some(TooClose), Some(Same)]),
        "Codex tried 2 versions · best: Same on evals"
    );
    assert_eq!(
        attempts_summary("an agent", &[None, None]),
        "An agent tried 2 versions"
    );
}

/// Attempts sit in one shut row under the version they were tried against; opening it lists
/// each, and a history without attempts has no such row.
#[test]
fn attempts_are_one_shut_row_under_their_version_until_opened() {
    let items = vec![
        item("sha256:head", true),
        attempt("sha256:try-2", "sha256:head", Some(ChangeVerdict::Better)),
        attempt("sha256:try-1", "sha256:head", None),
        item("sha256:old", false),
    ];
    let shut = history_rows(&items, &[]);
    let key = (revision("sha256:head"), "Claude".to_owned());
    assert_eq!(
        shut,
        [
            HistoryRow::Version(0),
            HistoryRow::Attempts(AttemptGroup {
                key: key.clone(),
                summary: "Claude tried 2 versions · best: Better on evals".into(),
                items: 1..3,
                open: false,
            }),
            HistoryRow::Version(3),
        ]
    );
    let open = history_rows(&items, std::slice::from_ref(&key));
    assert_eq!(
        open.iter()
            .filter(|row| matches!(row, HistoryRow::Version(_)))
            .count(),
        4
    );
    assert_eq!(open[2], HistoryRow::Version(1));
    assert_eq!(
        version_accessible_name(&items[1]),
        "Tried 4m ago, Better on evals, not published"
    );
    assert_eq!(
        version_accessible_name(&items[2]),
        "Tried 4m ago, not published"
    );

    let without = vec![item("sha256:head", true), item("sha256:old", false)];
    assert!(
        history_rows(&without, &[])
            .iter()
            .all(|row| matches!(row, HistoryRow::Version(_)))
    );
}

/// Read from the Library: each agent's attempts follow the published version they were tried
/// on, newest first, with their verdicts; only those on the current version can be used.
#[test]
#[allow(clippy::too_many_lines)] // One Library, read top to bottom.
fn attempts_follow_the_version_they_were_tried_on() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let authoring = storage::authoring::ResourceAuthoring::default();
    let resource = authoring.create_resource(
        root.path(),
        domain::inputs::CreateResourceInput {
            name: "History".into(),
            description: "First".into(),
            kind: ResourceKind::Skill,
            content: "# First".into(),
            tags: Vec::new(),
            invocation_policy: InvocationPolicy::default(),
        },
    )?;
    let mut store = storage::library_store::LibraryStore::open(root.path())?;
    let head = |store: &mut storage::library_store::LibraryStore| {
        store
            .resource_head(&resource.id)
            .ok()
            .flatten()
            .map(|head| head.revision_id)
            .ok_or("the Resource has no head")
    };
    let input = |content: &str| domain::inputs::UpdateResourceInput {
        id: resource.id.clone(),
        name: "History".into(),
        description: "First".into(),
        content: content.into(),
        tags: Vec::new(),
        invocation_policy: InvocationPolicy::default(),
    };
    let first = head(&mut store)?;
    let early = authoring.save_attempt(
        root.path(),
        input("# Codex tried"),
        &domain::lineage::Precondition::Head(first.clone()),
        "agent:codex",
    )?;
    authoring.update_resource(
        root.path(),
        input("# Second"),
        &domain::lineage::Precondition::Head(first.clone()),
    )?;
    let second = head(&mut store)?;
    let tries = ["# Try one", "# Try two"]
        .into_iter()
        .map(|content| {
            authoring.save_attempt(
                root.path(),
                input(content),
                &domain::lineage::Precondition::Head(second.clone()),
                "agent:claude-code",
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    let revisions = store.resource_revisions_including_unpublished(resource.id.as_str(), 32)?;
    let verdicts = BTreeMap::from([(
        tries[0].revision_id().clone(),
        comparison(ChangeVerdict::Better, &second, None),
    )]);

    let items = project_version_history(&revisions, &[], &verdicts, Local::now());
    let order: Vec<(&RevisionId, Option<&str>)> = items
        .iter()
        .map(|item| {
            (
                &item.revision_id,
                item.attempt.as_ref().map(|attempt| attempt.agent.as_str()),
            )
        })
        .collect();
    assert_eq!(order.len(), 5);
    assert_eq!(order[0], (&second, None));
    assert_eq!(order[1].1, Some("Claude"));
    assert_eq!(order[2].1, Some("Claude"));
    assert_eq!(order[3], (&first, None));
    assert_eq!(order[4], (early.revision_id(), Some("Codex")));
    assert!(items[0].is_current);
    let listed = |id: &RevisionId| {
        items
            .iter()
            .find(|item| &item.revision_id == id)
            .unwrap_or_else(|| panic!("the attempt is listed"))
    };
    assert_eq!(listed(tries[0].revision_id()).when, "Better on evals");
    assert_eq!(listed(tries[1].revision_id()).when, "");
    // Numbered in the order shown, so two tried the same minute read apart.
    assert_eq!(
        listed(tries[0].revision_id()).label,
        "Attempt 2 · tried just now"
    );
    assert_eq!(
        listed(tries[1].revision_id()).label,
        "Attempt 1 · tried just now"
    );
    assert_eq!(
        listed(tries[0].revision_id()).use_state,
        VersionUse::Available
    );
    assert_eq!(
        listed(early.revision_id()).use_state,
        VersionUse::TriedOnEarlier
    );
    let rows = history_rows(&items, &[]);
    let summaries: Vec<&str> = rows
        .iter()
        .filter_map(|row| match row {
            HistoryRow::Attempts(group) => Some(group.summary.as_str()),
            HistoryRow::Version(_) => None,
        })
        .collect();
    assert_eq!(
        summaries,
        [
            "Claude tried 2 versions · best: Better on evals",
            "Codex tried 1 version"
        ]
    );
    Ok(())
}

/// Use this version on an attempt publishes it on the version it was tried against (the
/// agent's fast-forward); a refusal because the published version moved says so and offers a
/// reload.
#[gpui::test]
#[allow(clippy::needless_pass_by_ref_mut)] // `#[gpui::test]` context.
fn use_this_version_on_an_attempt_publishes_it(cx: &mut TestAppContext) {
    let (history, mut cx) = history_window(cx);
    cx.update(|_, cx| {
        history.update(cx, |history, cx| {
            let selected = open_with(
                history,
                None,
                vec![
                    item("sha256:head", true),
                    attempt("sha256:try", "sha256:head", Some(ChangeVerdict::Better)),
                    item("sha256:old", false),
                ],
            );
            assert_eq!(
                selected,
                Some(revision("sha256:old")),
                "attempts wait in their shut group"
            );
            let key = (revision("sha256:head"), "Claude".to_owned());
            history.toggle_attempts(key.clone(), cx);
            assert_eq!(history.rows().len(), 4);
            let _ = history.begin_selection(revision("sha256:try"));
            let request = history
                .begin_restore()
                .unwrap_or_else(|error| panic!("use should start: {error}"));
            assert_eq!(request.attempt_by.as_deref(), Some("Claude"));
            assert_eq!(
                request.mutation(),
                LibraryMutation::PublishAttempt {
                    resource_id: desktop_app::test_id("resource:history"),
                    revision_id: revision("sha256:try"),
                    precondition: domain::lineage::Precondition::Head(revision("sha256:head")),
                }
            );
            let (message, stale) = restore_error_message(&LibraryMutationError::conflict(
                "The published version moved since this attempt was saved",
            ));
            assert_eq!((message, stale), (RESTORE_STALE, true));
            assert!(history.fail_restore(&request, message, stale));

            // Used: the list reloads with the attempt published and its siblings gone, and
            // focus goes to its row.
            let _ = history.begin_selection(revision("sha256:try"));
            let request = history
                .begin_restore()
                .unwrap_or_else(|error| panic!("use should start: {error}"));
            assert!(history.restore_committed(&request));
            let list = history
                .begin_list_request()
                .unwrap_or_else(|| panic!("an open history loads its list"));
            history.complete_list_request(
                &list,
                VersionListState::Loaded(Rc::from([
                    item("sha256:try", true),
                    item("sha256:head", false),
                    item("sha256:old", false),
                ])),
            );
            assert!(
                history
                    .rows()
                    .iter()
                    .all(|row| matches!(row, HistoryRow::Version(_))),
                "no attempt is left"
            );
            assert_eq!(
                history.focus_row,
                Some(FocusRow::Version(revision("sha256:try")))
            );

            // Shutting the group of the expanded attempt collapses it.
            let selected = open_with(
                history,
                Some("sha256:try"),
                vec![
                    item("sha256:head", true),
                    attempt("sha256:try", "sha256:head", None),
                ],
            );
            assert_eq!(
                selected,
                Some(revision("sha256:try")),
                "a requested attempt opens"
            );
            assert!(
                history
                    .rows()
                    .iter()
                    .any(|row| matches!(row, HistoryRow::Attempts(group) if group.open))
            );
            let _ = history.begin_selection(revision("sha256:try"));
            history.toggle_attempts(key, cx);
            assert_eq!(history.selected_index(), None);
        });
    });
}

/// A saved harness copy names its harness with the D11 wording and never shows its path.
#[test]
fn saved_copy_origin_label_names_its_harness_before_syncing() {
    use domain::harness::HarnessId::{ClaudeCode, Codex, Cursor, Pi};
    let label = |harness, path: &str| {
        revision_origin_label(
            Some(&RevisionOrigin::SavedFromHarness {
                harness,
                path: path.into(),
            }),
            false,
            &[],
            |_| None,
        )
    };
    assert_eq!(
        label(Cursor, "~/.cursor/skills/review"),
        "Saved from Cursor before syncing"
    );
    assert_eq!(
        label(ClaudeCode, "~/.claude/skills/review"),
        "Saved from Claude Code before syncing"
    );
    assert_eq!(
        label(Codex, "~/.agents/skills/review"),
        "Saved from Codex before syncing"
    );
    assert_eq!(
        label(Pi, "~/.pi/agent/skills/review"),
        "Saved from Pi before syncing"
    );
}

/// Read from the Library: a newer saved copy leaves the published head current, lists ungrouped
/// directly after the parent version it was saved against (before attempts), and diffs cleanly
/// against that parent revision.
#[test]
#[allow(clippy::too_many_lines)] // One Library lifecycle, read top to bottom.
fn saved_copies_stay_non_current_follow_their_parent_and_diff_against_it()
-> Result<(), Box<dyn std::error::Error>> {
    use domain::harness::HarnessId::{Cursor, Pi};
    use storage::authoring::{AdoptedResourceFile, SavedCopyOutcome};

    let root = tempfile::tempdir()?;
    let authoring = storage::authoring::ResourceAuthoring::default();
    let resource = authoring.create_resource(
        root.path(),
        domain::inputs::CreateResourceInput {
            name: "History".into(),
            description: "First".into(),
            kind: ResourceKind::Skill,
            content: "# First\nLine one.\n".into(),
            tags: Vec::new(),
            invocation_policy: InvocationPolicy::default(),
        },
    )?;
    let resource_id: ResourceId = desktop_app::test_id(resource.id.clone());
    let mut store = storage::library_store::LibraryStore::open(root.path())?;
    let head = |store: &mut storage::library_store::LibraryStore| {
        store
            .resource_head(&resource.id)
            .ok()
            .flatten()
            .map(|head| head.revision_id)
            .ok_or("the Resource has no head")
    };
    let file = |content: &str| {
        vec![AdoptedResourceFile {
            relative_path: "SKILL.md".into(),
            content: content.as_bytes().to_vec(),
            executable: false,
            media_type: "text/markdown".into(),
        }]
    };
    let first = head(&mut store)?;
    let cursor = source(Cursor, "/Users/ada/.cursor/skills/history");
    let pi = source(Pi, "/Users/ada/.pi/agent/skills/history");

    // Save a copy against the first published version.
    let SavedCopyOutcome::Saved(saved_on_first) = authoring.save_copy_revision(
        root.path(),
        &resource_id,
        &first,
        (&cursor, Cursor),
        file("# First\nCursor edit on v1.\n"),
    )?
    else {
        return Err("expected a saved copy on v1".into());
    };

    // Publish a second version, then save a newer harness copy and an unpublished attempt on it.
    authoring.update_resource(
        root.path(),
        domain::inputs::UpdateResourceInput {
            id: resource.id.clone(),
            name: "History".into(),
            description: "First".into(),
            content: "# Second\nKitling line.\n".into(),
            tags: Vec::new(),
            invocation_policy: InvocationPolicy::default(),
        },
        &domain::lineage::Precondition::Head(first.clone()),
    )?;
    let second = head(&mut store)?;
    let attempt = authoring.save_attempt(
        root.path(),
        domain::inputs::UpdateResourceInput {
            id: resource.id.clone(),
            name: "History".into(),
            description: "First".into(),
            content: "# Second\nClaude try.\n".into(),
            tags: Vec::new(),
            invocation_policy: InvocationPolicy::default(),
        },
        &domain::lineage::Precondition::Head(second.clone()),
        "agent:claude-code",
    )?;
    let SavedCopyOutcome::Saved(saved_on_second_cursor) = authoring.save_copy_revision(
        root.path(),
        &resource_id,
        &second,
        (&cursor, Cursor),
        file("# Second\nCursor line.\n"),
    )?
    else {
        return Err("expected Cursor saved copy on v2".into());
    };
    let SavedCopyOutcome::Saved(saved_on_second_pi) = authoring.save_copy_revision(
        root.path(),
        &resource_id,
        &second,
        (&pi, Pi),
        file("# Second\nPi line.\n"),
    )?
    else {
        return Err("expected Pi saved copy on v2".into());
    };

    let revisions = store.resource_revision_history(resource.id.as_str(), 32)?;
    let items = project_version_history(&revisions, &[], &BTreeMap::new(), Local::now());
    let summary: Vec<(&RevisionId, &str, bool, bool)> = items
        .iter()
        .map(|item| {
            (
                &item.revision_id,
                item.label.as_str(),
                item.is_current,
                item.attempt.is_some(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            (&second, "Edited in Kitling", true, false),
            (
                saved_on_second_pi.revision_id(),
                "Saved from Pi before syncing",
                false,
                false,
            ),
            (
                saved_on_second_cursor.revision_id(),
                "Saved from Cursor before syncing",
                false,
                false,
            ),
            (
                attempt.revision_id(),
                "Attempt 1 · tried just now",
                false,
                true,
            ),
            (&first, "Edited in Kitling", false, false),
            (
                saved_on_first.revision_id(),
                "Saved from Cursor before syncing",
                false,
                false,
            ),
        ]
    );
    // Saved copies are not grouped like attempts, and both current-parent and earlier-parent
    // saved copies remain restorable (`VersionUse::Available`).
    let rows = history_rows(&items, &[]);
    assert!(matches!(rows[0], HistoryRow::Version(0)));
    assert!(matches!(rows[1], HistoryRow::Version(1)));
    assert!(matches!(rows[2], HistoryRow::Version(2)));
    assert!(matches!(rows[3], HistoryRow::Attempts(_)));
    assert!(matches!(rows[4], HistoryRow::Version(4)));
    assert!(matches!(rows[5], HistoryRow::Version(5)));
    assert_eq!(items[1].use_state, VersionUse::Available);
    assert_eq!(items[2].use_state, VersionUse::Available);
    assert_eq!(items[5].use_state, VersionUse::Available);
    assert_eq!(
        version_accessible_name(&items[2]),
        "Saved from Cursor before syncing, just now"
    );

    // The diff of a saved copy compares it cleanly against its parent revision (v2).
    let changes = store.revision_changes(&resource_id, saved_on_second_cursor.revision_id())?;
    assert_eq!(changes.base.as_ref(), Some(&second));
    assert_eq!(changes.files.len(), 1);
    assert_eq!(changes.files[0].path, "SKILL.md");
    assert_eq!(changes.files[0].presence, FilePresence::Kept);
    let ContentChanges::Text(text) = &changes.files[0].content else {
        return Err("expected text diff for SKILL.md".into());
    };
    assert_eq!((text.added, text.removed), (1, 1));
    assert_eq!(
        text.lines,
        [
            ChangedLine::Unchanged("# Second".into()),
            ChangedLine::Removed("Kitling line.".into()),
            ChangedLine::Added("Cursor line.".into()),
        ]
    );
    Ok(())
}

/// Use this version on a saved copy (whether saved against the current head or an earlier
/// version) sends `RestoreRevision` with the listed current head as `expected_head_revision_id`.
#[gpui::test]
#[expect(
    clippy::needless_pass_by_ref_mut,
    reason = "`#[gpui::test]` passes its context by mutable reference"
)]
fn use_this_version_on_a_saved_copy_restores_with_the_expected_head(cx: &mut TestAppContext) {
    let (history, mut cx) = history_window(cx);
    cx.update(|_, cx| {
        history.update(cx, |history, _| {
            let saved_on_head = VersionHistoryItem {
                label: "Saved from Cursor before syncing".into(),
                ..item("sha256:saved-head", false)
            };
            let saved_on_old = VersionHistoryItem {
                label: "Saved from Cursor before syncing".into(),
                ..item("sha256:saved-old", false)
            };
            let selected = open_with(
                history,
                None,
                vec![
                    item("sha256:head", true),
                    saved_on_head,
                    item("sha256:old", false),
                    saved_on_old,
                ],
            );
            // Opening expands the newest non-current version (the saved copy on the head).
            assert_eq!(selected, Some(revision("sha256:saved-head")));

            let diff = history
                .begin_selection(revision("sha256:saved-head"))
                .unwrap_or_else(|| panic!("saved copy is compared"));
            assert_eq!(
                diff.subject,
                DiffSubject::Version(revision("sha256:saved-head"))
            );
            let request = history
                .begin_restore()
                .unwrap_or_else(|error| panic!("restore should start: {error}"));
            assert_eq!(request.attempt_by, None);
            assert_eq!(
                request.mutation(),
                LibraryMutation::RestoreRevision {
                    resource_id: desktop_app::test_id("resource:history"),
                    revision_id: revision("sha256:saved-head"),
                    expected_head_revision_id: revision("sha256:head"),
                }
            );
            assert!(history.restore_committed(&request));

            // A saved copy against an earlier version also restores against the current head.
            let _ = history.begin_selection(revision("sha256:saved-old"));
            let request = history
                .begin_restore()
                .unwrap_or_else(|error| panic!("restore should start: {error}"));
            assert_eq!(request.attempt_by, None);
            assert_eq!(
                request.mutation(),
                LibraryMutation::RestoreRevision {
                    resource_id: desktop_app::test_id("resource:history"),
                    revision_id: revision("sha256:saved-old"),
                    expected_head_revision_id: revision("sha256:head"),
                }
            );
        });
    });
}
