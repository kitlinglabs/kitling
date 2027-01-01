//! Tests for `resource_presenters.rs`.

use super::*;
use desktop_app::resource_test_support::{test_receipt, test_target};
use domain::installation::InstallationReceipt;
use domain::resource::ResourceKind;

#[test]
fn resource_row_summaries_are_single_line_for_uniform_list_layout() {
    assert_eq!(
        resource_description_summary("Review\n\nchanges\tcarefully. "),
        "Review changes carefully."
    );
}

#[test]
fn row_summaries_drop_model_trigger_boilerplate() {
    let cases = [
        (
            "This skill should be used when the user asks to \"design me a logo\", \"create an SVG logo\".",
            "Design me a logo, create an SVG logo.",
        ),
        (
            "Review schemas and plan their evolution.. Use when designing tables.",
            "Review schemas and plan their evolution.",
        ),
        (
            "CRITICAL: Use for ALL Rust questions including errors, design, and coding.",
            "ALL Rust questions including errors, design, and coding.",
        ),
        (
            "CRITICAL: Use for concurrency/async. Triggers: E0277 Send Sync, thread, spawn",
            "Concurrency/async.",
        ),
        (
            "Use when designing domain error handling. Keywords: domain error, retry",
            "Designing domain error handling.",
        ),
        (
            "Generate or edit raster images when the task benefits from bitmaps. Use when Codex needs art.",
            "Generate or edit raster images when the task benefits from bitmaps.",
        ),
        (
            "Apply Socratic reasoning for deep analysis. Use only when the user explicitly asks.",
            "Apply Socratic reasoning for deep analysis.",
        ),
        (
            "Build AI agents on Cloudflare Workers. Load when creating stateful agents.",
            "Build AI agents on Cloudflare Workers.",
        ),
        (
            "Use this agent when you need to review code for adherence to project guidelines.",
            "Review code for adherence to project guidelines.",
        ),
        (
            "Use this agent when you need marketing strategy or SEO guidance.",
            "Marketing strategy or SEO guidance.",
        ),
        (
            "Use this agent to verify that an application is configured.",
            "Verify that an application is configured.",
        ),
        (
            "Use this agent when the user asks to \"create an agent\".",
            "When the user asks to \"create an agent\".",
        ),
        (
            "Use this skill whenever the user names a Word file.",
            "Whenever the user names a Word file.",
        ),
        (
            "Use this agent proactively after writing code.",
            "Use this agent proactively after writing code.",
        ),
        // Useful "Use for" guidance after the first sentence is kept.
        (
            "Activate backend engineer persona. Use for API design and database work.",
            "Activate backend engineer persona. Use for API design and database work.",
        ),
    ];
    for (description, summary) in cases {
        assert_eq!(resource_description_summary(description), summary);
    }
}

#[test]
fn preview_headings_are_no_larger_than_the_pane_title() {
    for level in 1..=6 {
        assert!(resource_content_heading_font_size_px(level) <= 18.);
    }
}

/// A detail with one native source per `(harness, status)` and one receipt per
/// `(harness, status)`.
fn detail_with_copies(
    sources: &[(domain::harness::HarnessId, SourceStatus)],
    receipts: &[(domain::harness::HarnessId, InstallationStatus)],
) -> engine::read_models::ResourceDetail {
    let mut detail = desktop_app::resource_test_support::test_resource_detail(
        "resource-1",
        "revision",
        "Read me",
    );
    let mut fields = (*detail.resource).clone();
    fields.sources = sources
        .iter()
        .map(|(harness, status)| domain::resource::NativeSourceRef {
            id: format!("source-{harness:?}"),
            harness: *harness,
            scope: domain::resource::Scope::User,
            project_id: None,
            logical_path: format!("/native/{harness:?}/skills/review"),
            real_path: format!("/native/{harness:?}/skills/review"),
            format: domain::resource::RepresentationFormat::AgentSkill,
            adopted_digest: "bundle".into(),
            delivered_bundle_digest: None,
            status: *status,
            ownership: domain::resource::SourceOwnership::Uncommitted,
            approved_digest: None,
            observed_digest: None,
        })
        .collect();
    detail.resource = domain::resource::Resource::try_from_fields(fields)
        .unwrap_or_else(|error| panic!("test resource should be valid: {error}"));
    detail.installation_receipts = receipts
        .iter()
        .map(|(harness, status)| {
            let root = format!("/installed/{harness:?}/skills/review");
            domain::installation::InstallationReceipt {
                id: desktop_app::test_id(format!("installation-{harness:?}")),
                absolute_path: root.clone(),
                ..test_receipt(&format!("{harness:?}"), *harness, &root, *status)
            }
        })
        .collect();
    detail
}

/// `detail` with the plugin acme-tools providing Target `target_id`, and Kitling's copy there
/// removable on its own when `removable`.
pub(crate) fn provided_by_acme(
    mut detail: engine::read_models::ResourceDetail,
    target_id: &str,
    removable: bool,
) -> engine::read_models::ResourceDetail {
    detail.plugin_provided = vec![engine::read_models::PluginProvidedTarget {
        target_id: target_id.into(),
        plugin: "acme-tools".into(),
        marketplace_repository: None,
        plugin_id: None,
        switch: None,
        from: None,
    }];
    if removable {
        detail.removable_copies = vec![target_id.into()];
    }
    detail
}

/// `detail_with_copies` with a user Target per receipt, the Claude Code one provided by
/// the plugin acme-tools and its copy removable.
fn provided_detail(
    receipts: &[(domain::harness::HarnessId, InstallationStatus)],
) -> engine::read_models::ResourceDetail {
    let mut detail = detail_with_copies(&[], receipts);
    detail.targets = [
        domain::harness::HarnessId::ClaudeCode,
        domain::harness::HarnessId::Codex,
    ]
    .into_iter()
    .map(|harness| test_target(&format!("target-{harness:?}"), harness))
    .collect();
    provided_by_acme(detail, "target-ClaudeCode", true)
}

fn plugin_state(
    detail: &engine::read_models::ResourceDetail,
    removal: Option<&PluginCopyRemoval>,
) -> PluginLineState {
    let lines = plugin_lines(detail, removal, None);
    assert_eq!(lines.len(), 1, "one provided Target, one line");
    lines[0].state
}

fn removal(phase: PluginCopyPhase) -> PluginCopyRemoval {
    PluginCopyRemoval {
        resource_id: desktop_app::test_id("resource-1"),
        target_id: "target-ClaudeCode".into(),
        phase,
    }
}

#[test]
fn a_plugin_provided_target_shows_one_line_and_its_copy_asks_for_nothing_else() {
    let detail = provided_detail(&[
        (
            domain::harness::HarnessId::ClaudeCode,
            InstallationStatus::Outdated,
        ),
        (
            domain::harness::HarnessId::Codex,
            InstallationStatus::InSync,
        ),
    ]);

    assert_eq!(
        plugin_lines(&detail, None, None),
        [PluginLine {
            target_id: "target-ClaudeCode".into(),
            harness: domain::harness::HarnessId::ClaudeCode,
            text: "Claude Code plugin".into(),
            reason: "Loaded from its own plugin, acme-tools.".into(),
            state: PluginLineState::Removable,
            acted_on: false,
            uninstall: None,
            maybe: false,
        }]
    );
    assert_eq!(delivery_exception(&detail, None), None);
    assert!(
        installation_facts(&detail, None)
            .iter()
            .all(|fact| fact.status.is_none())
    );
}

#[test]
fn the_remove_copy_alert_names_the_marketplace_repository() {
    let mut provided = engine::read_models::PluginProvidedTarget {
        target_id: "target".into(),
        plugin: "acme-tools".into(),
        marketplace_repository: Some("github.com/acme/marketplace".into()),
        plugin_id: None,
        switch: None,
        from: None,
    };
    assert_eq!(
        remove_copy_prompt_detail("Claude Code", &provided),
        "Claude Code loads it from acme-tools (github.com/acme/marketplace). Nothing else is \
             removed."
    );
    provided.marketplace_repository = None;
    assert_eq!(
        remove_copy_prompt_detail("Claude Code", &provided),
        "Claude Code loads it from acme-tools. Nothing else is removed."
    );
}

/// The taken copy for the edited delivered copy at `target_id` of a `detail_with_copies` detail,
/// as the read model lists it.
fn edited_copy(target_id: &str) -> engine::read_models::TakenCopy {
    let harness = target_id.trim_start_matches("target-");
    engine::read_models::TakenCopy {
        target_ids: vec![target_id.into()],
        path: format!("/installed/{harness}/skills/review"),
        reason: engine::read_models::TakenCopyReason::Unreadable(
            "its frontmatter isn't valid".into(),
        ),
        version: None,
    }
}

#[test]
fn the_attention_lines_leave_out_only_what_another_line_names() {
    use domain::harness::HarnessId::{ClaudeCode, Codex};
    let mut detail = provided_detail(&[
        (ClaudeCode, InstallationStatus::Modified),
        (Codex, InstallationStatus::Missing),
    ]);
    detail.removable_copies.clear();
    detail.taken_copies = vec![edited_copy("target-ClaudeCode")];
    let exception = delivery_exception(&detail, None);
    assert_eq!(exception, None, "the edit is named on its taken copy line");
    let facts = installation_facts(&detail, None);
    let taken = taken_copy_targets(&detail);
    let attention = attention_locations(&facts, &taken, exception.as_ref());
    assert_eq!(
        attention.iter().map(attention_text).collect::<Vec<_>>(),
        ["Codex: Missing"],
        "the Missing Codex copy still needs attention"
    );
    assert_eq!(
        attention_locations(&facts, &[], exception.as_ref()).len(),
        2,
        "an edit no line names gets a line"
    );

    // The exception line names its own copy, not a Missing one in the same harness.
    let detail = detail_with_copies(&[], &[(Codex, InstallationStatus::Outdated)]);
    let exception = delivery_exception(&detail, None);
    assert_eq!(exception, Some(DeliveryException::Outdated(Codex)));
    let facts = installation_facts(&detail, None);
    assert!(attention_locations(&facts, &[], exception.as_ref()).is_empty());
    let mut missing = facts[0].clone();
    missing.path = "/installed/Codex/project/skills/review".into();
    missing.status = Some("Missing");
    missing.target_id = None;
    missing.place = "kitling".into();
    let attention = attention_locations(&[facts[0].clone(), missing], &[], exception.as_ref());
    assert_eq!(
        attention.iter().map(attention_text).collect::<Vec<_>>(),
        ["Codex in kitling: Missing"]
    );
}

#[test]
fn remove_copy_is_offered_only_for_a_copy_removable_on_its_own() {
    let mut detail = provided_detail(&[(
        domain::harness::HarnessId::ClaudeCode,
        InstallationStatus::InSync,
    )]);
    assert_eq!(plugin_state(&detail, None), PluginLineState::Removable);
    detail.removable_copies.clear();
    assert_eq!(plugin_state(&detail, None), PluginLineState::Settled);
}

#[test]
fn an_edited_provided_copy_shows_its_edits_on_the_plugin_line() {
    let mut detail = provided_detail(&[(
        domain::harness::HarnessId::ClaudeCode,
        InstallationStatus::Modified,
    )]);
    // The read model never lists a modified copy as removable.
    detail.removable_copies.clear();
    detail.taken_copies = vec![edited_copy("target-ClaudeCode")];
    assert_eq!(plugin_state(&detail, None), PluginLineState::Edited);
    assert_eq!(delivery_exception(&detail, None), None);
    let facts = installation_facts(&detail, None);
    assert!(
        facts.iter().any(|fact| fact.status.is_some()),
        "the edited copy is marked"
    );
    assert!(attention_locations(&facts, &taken_copy_targets(&detail), None).is_empty());
    assert_eq!(taken_copy_kinds(&detail), [TakenCopyKind::Unreadable]);
    assert_eq!(
        plugin_state(
            &detail,
            Some(&removal(PluginCopyPhase::Failed(COPY_CHANGED)))
        ),
        PluginLineState::Edited,
        "an edit wins over a failed Remove copy that found it"
    );
}

#[test]
fn remove_copy_steps_replace_the_action_in_place() {
    let mut detail = provided_detail(&[(
        domain::harness::HarnessId::ClaudeCode,
        InstallationStatus::InSync,
    )]);
    assert_eq!(
        plugin_state(&detail, Some(&removal(PluginCopyPhase::Removing))),
        PluginLineState::Removing
    );
    assert_eq!(
        plugin_state(
            &detail,
            Some(&removal(PluginCopyPhase::Failed(COPY_NOT_REMOVED)))
        ),
        PluginLineState::Failed {
            text: COPY_NOT_REMOVED,
            retry: true
        }
    );
    assert!(plugin_lines(&detail, Some(&removal(PluginCopyPhase::Removing)), None)[0].acted_on);
    let elsewhere = PluginCopyRemoval {
        resource_id: desktop_app::test_id("resource-2"),
        ..removal(PluginCopyPhase::Removing)
    };
    assert_eq!(
        plugin_state(&detail, Some(&elsewhere)),
        PluginLineState::Removable
    );

    // The copy is gone: the line stays, says so, and offers nothing.
    detail.installation_receipts.clear();
    detail.removable_copies.clear();
    assert_eq!(
        plugin_state(&detail, Some(&removal(PluginCopyPhase::Removed))),
        PluginLineState::Removed
    );
    assert_eq!(
        plugin_state(
            &detail,
            Some(&removal(PluginCopyPhase::Failed(COPY_CHANGED)))
        ),
        PluginLineState::Failed {
            text: COPY_CHANGED,
            retry: false
        }
    );
    assert_eq!(plugin_state(&detail, None), PluginLineState::Settled);
}

#[test]
fn several_provided_targets_list_in_order_with_their_project() {
    let mut detail = provided_detail(&[]);
    detail.targets[1].harness = domain::harness::HarnessId::ClaudeCode;
    detail.targets[1].scope = domain::resource::Scope::Project;
    detail.targets[1].label = "comfy-app".into();
    detail
        .plugin_provided
        .push(engine::read_models::PluginProvidedTarget {
            target_id: "target-Codex".into(),
            plugin: "acme-tools".into(),
            marketplace_repository: None,
            plugin_id: None,
            switch: None,
            from: None,
        });
    let texts = plugin_lines(&detail, None, None)
        .into_iter()
        .map(|line| line.text)
        .collect::<Vec<_>>();
    assert_eq!(
        texts,
        ["Claude Code plugin", "Claude Code plugin in comfy-app"]
    );
}

#[test]
fn a_plugin_provided_resource_is_never_installed_nowhere() {
    let mut detail = provided_detail(&[]);
    let mut fields = (*detail.resource).clone();
    fields.sources = detail_with_copies(
        &[(
            domain::harness::HarnessId::ClaudeCode,
            SourceStatus::Missing,
        )],
        &[],
    )
    .resource
    .sources
    .clone();
    detail.resource = domain::resource::Resource::try_from_fields(fields)
        .unwrap_or_else(|error| panic!("test resource should be valid: {error}"));
    assert!(!resource_detail_not_installed_anywhere(&detail));
    detail.plugin_provided.clear();
    assert!(resource_detail_not_installed_anywhere(&detail));
}

#[test]
fn delivery_exceptions_name_one_harness_that_did_not_get_the_current_version() {
    use domain::harness::HarnessId::{ClaudeCode, Codex, Cursor};
    let exception = |sources: &[_], receipts: &[_]| {
        delivery_exception(&detail_with_copies(sources, receipts), None)
    };
    assert_eq!(
        exception(
            &[(ClaudeCode, SourceStatus::InSync)],
            &[(Codex, InstallationStatus::InSync)]
        ),
        None,
        "a normal, delivered save says nothing"
    );
    assert_eq!(
        exception(&[], &[(Cursor, InstallationStatus::Outdated)]),
        Some(DeliveryException::Outdated(Cursor))
    );
    assert_eq!(
        exception(&[], &[(Cursor, InstallationStatus::Blocked)]),
        Some(DeliveryException::Blocked(Cursor))
    );
    assert_eq!(
        exception(
            &[],
            &[
                (Codex, InstallationStatus::Modified),
                (Cursor, InstallationStatus::Outdated)
            ]
        ),
        Some(DeliveryException::Outdated(Cursor))
    );
    assert_eq!(
        exception(&[], &[(Codex, InstallationStatus::Modified)]),
        None
    );
}

#[test]
fn an_adopted_head_names_the_harness_it_was_changed_in() {
    use domain::harness::HarnessId::{ClaudeCode, Codex};
    use domain::revision::RevisionOrigin;
    let detail = detail_with_copies(
        &[
            (ClaudeCode, SourceStatus::InSync),
            (Codex, SourceStatus::InSync),
        ],
        &[],
    );
    let adopted = RevisionOrigin::AdoptedFromSource {
        path: "/native/ClaudeCode/skills/review/SKILL.md".into(),
    };
    assert_eq!(
        delivery_exception(&detail, Some((&adopted, false, Some("5m ago".into())))),
        Some(DeliveryException::ChangedOutside {
            harness: Some(ClaudeCode),
            when: Some("5m ago".into()),
        })
    );
    assert_eq!(
        delivery_exception(
            &detail,
            Some((
                &RevisionOrigin::EditedInKitling,
                false,
                Some("5m ago".into())
            )),
        ),
        None
    );
    assert_eq!(
        delivery_exception_copy(&DeliveryException::ChangedOutside {
            harness: Some(ClaudeCode),
            when: Some("5m ago".into()),
        }),
        (
            "Changed in Claude Code 5m ago".to_owned(),
            Some("View change")
        )
    );
    assert_eq!(
        delivery_exception_copy(&DeliveryException::Outdated(Codex)),
        ("Latest version not in Codex yet".to_owned(), None)
    );
    assert_eq!(
        delivery_exception_copy(&DeliveryException::Blocked(Codex)),
        ("Needs review in Codex".to_owned(), None)
    );
}

#[test]
fn portable_and_legacy_origin_paths_name_the_lone_harness() {
    use domain::harness::HarnessId::{ClaudeCode, Cursor};
    use domain::resource::{NativeSourceRef, RepresentationFormat, Scope};
    let source = |harness, scope, path: &str| NativeSourceRef {
        id: format!("source-{harness:?}-{scope:?}"),
        harness,
        scope,
        project_id: None,
        logical_path: path.into(),
        real_path: path.into(),
        format: RepresentationFormat::AgentSkill,
        adopted_digest: "bundle".into(),
        delivered_bundle_digest: None,
        status: SourceStatus::InSync,
        ownership: domain::resource::SourceOwnership::Uncommitted,
        approved_digest: None,
        observed_digest: None,
    };
    let sources = [
        source(ClaudeCode, Scope::User, "/Users/ada/.claude/skills/review"),
        source(
            Cursor,
            Scope::Project,
            "/Users/ada/code/app/.cursor/skills/review",
        ),
    ];
    let reading = |path| lone_harness_reading(&sources, path);
    assert_eq!(reading("~/.claude/skills/review"), Some(ClaudeCode));
    assert_eq!(
        reading("~/.claude/skills/review/SKILL.md"),
        Some(ClaudeCode)
    );
    assert_eq!(reading(".cursor/skills/review"), Some(Cursor));
    assert_eq!(
        reading("/Users/ada/.claude/skills/review/SKILL.md"),
        Some(ClaudeCode)
    );
    assert_eq!(
        reading("/Users/ada/code/app/.cursor/skills/review"),
        Some(Cursor)
    );
    assert_eq!(
        reading("review"),
        None,
        "a bare bundle name both folders end with names neither"
    );
    assert_eq!(
        reading("laude/skills/review"),
        None,
        "matching is by whole path components"
    );
    assert_eq!(reading("/Users/bo/.claude/skills/review"), None);
    assert_eq!(reading("~"), None);
    assert_eq!(reading("."), None);
    assert_eq!(reading(""), None);
}

#[test]
fn an_adopted_first_version_is_not_an_outside_change() {
    use domain::harness::HarnessId::ClaudeCode;
    use domain::revision::RevisionOrigin;
    let detail = detail_with_copies(&[(ClaudeCode, SourceStatus::InSync)], &[]);
    let adopted = RevisionOrigin::AdoptedFromSource {
        path: "/native/ClaudeCode/skills/review".into(),
    };
    assert_eq!(
        delivery_exception(&detail, Some((&adopted, true, Some("just now".into())))),
        None
    );
    let imported = RevisionOrigin::AdoptedFromSource {
        path: "/Users/ada/Downloads/review.md".into(),
    };
    assert_eq!(
        delivery_exception(&detail, Some((&imported, true, Some("just now".into())))),
        None
    );
}

#[test]
fn an_adopted_head_in_a_shared_folder_names_no_harness() {
    use domain::harness::HarnessId::{Codex, Cursor};
    use domain::revision::RevisionOrigin;
    let mut detail = detail_with_copies(
        &[
            (Codex, SourceStatus::InSync),
            (Cursor, SourceStatus::InSync),
        ],
        &[],
    );
    let mut fields = (*detail.resource).clone();
    for source in &mut fields.sources {
        source.logical_path = "/Users/ada/.agents/skills/imagegen".into();
        source.real_path = "/Users/ada/.agents/skills/imagegen".into();
    }
    detail.resource = domain::resource::Resource::try_from_fields(fields)
        .unwrap_or_else(|error| panic!("test resource should be valid: {error}"));
    let adopted = RevisionOrigin::AdoptedFromSource {
        path: "/Users/ada/.agents/skills/imagegen/SKILL.md".into(),
    };
    let exception = delivery_exception(&detail, Some((&adopted, false, Some("5m ago".into()))));
    assert_eq!(
        exception,
        Some(DeliveryException::ChangedOutside {
            harness: None,
            when: Some("5m ago".into()),
        })
    );
    assert_eq!(
        exception.map(|exception| delivery_exception_copy(&exception)),
        Some((
            "Changed outside Kitling 5m ago".to_owned(),
            Some("View change")
        ))
    );
}

#[test]
fn installation_facts_name_the_place_and_shorten_home_paths() {
    use domain::{harness::HarnessId, resource::Scope};
    let global = installation_fact(
        HarnessId::ClaudeCode,
        Scope::User,
        "User",
        "/Users/ada/.claude/skills/review",
        None,
        Some("/Users/ada"),
    );
    assert_eq!(global.place, "All projects");
    assert_eq!(global.path, "~/.claude/skills/review");
    assert_eq!(global.status, None, "an in-sync copy needs no status");

    let project = installation_fact(
        HarnessId::Codex,
        Scope::Project,
        "kitling",
        "/work/kitling/.codex/skills/review",
        Some(installation_status_label(InstallationStatus::Outdated)),
        Some("/Users/ada"),
    );
    assert_eq!(project.place, "kitling");
    assert_eq!(project.path, "/work/kitling/.codex/skills/review");
    assert_eq!(project.status, Some("Update available"));
}

#[test]
fn installation_facts_include_adopted_native_sources() {
    use domain::{harness::HarnessId, resource::Scope};
    let mut detail = desktop_app::resource_test_support::test_resource_detail(
        "resource-1",
        "revision",
        "Read me",
    );
    let source = |harness, path: &str, status| domain::resource::NativeSourceRef {
        id: format!("source-{harness:?}"),
        harness,
        scope: Scope::User,
        project_id: None,
        logical_path: path.into(),
        real_path: path.into(),
        format: domain::resource::RepresentationFormat::AgentSkill,
        adopted_digest: "bundle".into(),
        delivered_bundle_digest: None,
        status,
        ownership: domain::resource::SourceOwnership::Uncommitted,
        approved_digest: None,
        observed_digest: None,
    };
    let mut fields = (*detail.resource).clone();
    fields.sources = vec![
        source(
            HarnessId::ClaudeCode,
            "/native/.claude/skills/socratic-reasoning/SKILL.md",
            SourceStatus::InSync,
        ),
        source(
            HarnessId::Codex,
            "/native/.codex/skills/socratic-reasoning",
            SourceStatus::Missing,
        ),
    ];
    detail.resource = domain::resource::Resource::try_from_fields(fields)
        .unwrap_or_else(|error| panic!("test resource should be valid: {error}"));
    assert!(!resource_detail_not_installed_anywhere(&detail));

    let facts = installation_facts(&detail, None);
    assert_eq!(
        facts.len(),
        1,
        "a Resource found in Claude Code's skills folder is installed there"
    );
    assert_eq!(facts[0].harness, HarnessId::ClaudeCode);
    assert_eq!(facts[0].place, "All projects");
    assert_eq!(facts[0].status, None);
    assert!(
        facts.iter().all(|fact| fact.harness != HarnessId::Codex),
        "a Missing source is not an installation"
    );
}

#[test]
fn installation_facts_show_a_delivered_source_once_and_label_its_project() {
    use domain::{harness::HarnessId, resource::Scope};
    let mut detail = desktop_app::resource_test_support::test_resource_detail(
        "resource-1",
        "revision",
        "Read me",
    );
    let source = |harness, scope, project_id: Option<&str>, path: &str, status| {
        domain::resource::NativeSourceRef {
            id: format!("source-{harness:?}"),
            harness,
            scope,
            project_id: project_id.map(ToOwned::to_owned),
            logical_path: path.into(),
            real_path: path.into(),
            format: domain::resource::RepresentationFormat::AgentSkill,
            adopted_digest: "bundle".into(),
            delivered_bundle_digest: None,
            status,
            ownership: domain::resource::SourceOwnership::Uncommitted,
            approved_digest: None,
            observed_digest: None,
        }
    };
    let mut fields = (*detail.resource).clone();
    fields.sources = vec![
        source(
            HarnessId::ClaudeCode,
            Scope::User,
            None,
            "/native/.claude/skills/review",
            SourceStatus::InSync,
        ),
        source(
            HarnessId::Codex,
            Scope::Project,
            Some("project-1"),
            "/work/kitling/.codex/skills/review",
            SourceStatus::InSync,
        ),
    ];
    detail.resource = domain::resource::Resource::try_from_fields(fields)
        .unwrap_or_else(|error| panic!("test resource should be valid: {error}"));
    detail.projects = vec![domain::library::Project {
        id: "project-1".into(),
        name: "kitling".into(),
        path: "/work/kitling".into(),
        resource_ids: Vec::new(),
    }];
    detail.installation_receipts = vec![domain::installation::InstallationReceipt {
        id: desktop_app::test_id("installation-1"),
        resource_id: detail.resource.id.clone(),
        target_id: desktop_app::test_id("target-1"),
        harness: HarnessId::ClaudeCode,
        scope: Scope::User,
        target_label: "User".into(),
        absolute_path: "/native/.claude/skills/review/SKILL.md".into(),
        artifact_root: "/native/.claude/skills/review".into(),
        digest: "digest".into(),
        files: Vec::new(),
        installed_at: String::new(),
        status: InstallationStatus::Outdated,
        shared_skill_harnesses: Vec::new(),
        linked_alias: None,
    }];

    let facts = installation_facts(&detail, None);
    assert_eq!(
        facts.len(),
        2,
        "the delivered Claude Code copy is shown once"
    );
    let claude = &facts[0];
    assert_eq!(claude.harness, HarnessId::ClaudeCode);
    assert_eq!(
        claude.status,
        Some(installation_status_label(InstallationStatus::Outdated)),
        "the receipt wins over the source it delivered"
    );
    let codex = &facts[1];
    assert_eq!(codex.harness, HarnessId::Codex);
    assert_eq!(codex.place, "kitling");
    assert_eq!(codex.path, "/work/kitling/.codex/skills/review");
    assert_eq!(codex.status, None, "an in-sync source needs no status");
}

#[test]
fn a_target_reading_another_harness_folder_says_so() {
    use domain::{harness::HarnessId, resource::Scope};
    let mut detail = desktop_app::resource_test_support::test_resource_detail(
        "resource-1",
        "revision",
        "Read me",
    );
    let receipt = |id: &str, harness, label: &str, path: &str| InstallationReceipt {
        scope: Scope::Project,
        target_label: label.into(),
        installed_at: String::new(),
        ..test_receipt(id, harness, path, InstallationStatus::InSync)
    };
    let owner = receipt(
        "owner",
        HarnessId::Codex,
        "Codex in kitling",
        "/work/kitling/.agents/skills/review",
    );
    let mut reader = receipt(
        "reader",
        HarnessId::ClaudeCode,
        "Claude Code in kitling",
        "/work/kitling/.claude/skills/review",
    );
    reader.linked_alias = Some(domain::installation::LinkedAlias {
        resource_kind: ResourceKind::Skill,
        owner_target_id: owner.target_id.clone(),
        owner_receipt_id: owner.id.clone(),
        owner_path: owner.artifact_root.clone(),
        owner_digest: "digest".into(),
        link_text: String::new(),
        shared_skill_harnesses: Vec::new(),
        through_folder: true,
    });
    detail.installation_receipts = vec![owner, reader];

    let facts = installation_facts(&detail, None);
    let places = facts
        .iter()
        .map(|fact| (fact.harness, fact.place.as_str(), fact.status))
        .collect::<Vec<_>>();
    assert_eq!(
        places,
        vec![
            (
                HarnessId::ClaudeCode,
                "Claude Code in kitling, reads Codex's folder",
                None
            ),
            (HarnessId::Codex, "Codex in kitling", None),
        ]
    );
}

#[test]
fn row_summaries_fall_back_to_the_description_when_only_boilerplate_remains() {
    assert_eq!(resource_description_summary("Use when"), "Use when");
}

#[test]
fn not_installed_anywhere_phrase_is_the_lowercased_badge() {
    assert_eq!(
        NOT_INSTALLED_ANYWHERE_PHRASE,
        NOT_INSTALLED_ANYWHERE_LABEL.to_lowercase()
    );
}

#[test]
fn harness_status_is_silent_in_sync_and_prefers_the_installation() {
    assert_eq!(
        harness_resource_status_label(
            Some(SourceStatus::Missing),
            Some(InstallationStatus::InSync)
        ),
        None,
        "an in-sync installation needs no status"
    );
    assert_eq!(
        harness_resource_status_label(Some(SourceStatus::InSync), None),
        None
    );
    assert_eq!(harness_resource_status_label(None, None), None);
    assert_eq!(
        harness_resource_status_label(
            Some(SourceStatus::Missing),
            Some(InstallationStatus::Outdated)
        ),
        Some(installation_status_label(InstallationStatus::Outdated)),
        "an installation's status wins over its source's"
    );
    assert!(harness_resource_status_label(Some(SourceStatus::Missing), None).is_some());
}

#[test]
fn only_missing_sources_without_active_installations_are_installed_nowhere() {
    use InstallationStatus as Installation;
    use SourceStatus as Source;
    assert!(not_installed_anywhere([Source::Missing], []));
    assert!(not_installed_anywhere(
        [Source::Missing, Source::Missing],
        [Installation::Missing, Installation::NotInstalled],
    ));
    assert!(!not_installed_anywhere(
        [Source::Missing, Source::InSync],
        []
    ));
    assert!(!not_installed_anywhere(
        [Source::Missing],
        [Installation::InSync]
    ));
    assert!(!not_installed_anywhere(
        [Source::Missing],
        [Installation::Outdated]
    ));
    assert!(
        !not_installed_anywhere([], []),
        "a resource that never had a source is not flagged"
    );
}

#[test]
fn resource_content_body_hides_only_complete_yaml_frontmatter() {
    assert_eq!(
        resource_content_body("---\nname: review\ndescription: Review\n---\n\n# Review\n"),
        "# Review\n"
    );
    assert_eq!(
        resource_content_body("---\r\nname: review\r\n---\r\n\r\n# Review\r\n"),
        "# Review\r\n"
    );
    assert_eq!(resource_content_body("# Review\n"), "# Review\n");
    assert_eq!(
        resource_content_body("---\nname: review\n# Review\n"),
        "---\nname: review\n# Review\n"
    );
}

#[test]
fn duplicate_leading_title_removes_only_the_repeat() {
    assert_eq!(
        duplicate_leading_title("---\nname: review\n---\n\n# Review\n\n# Review\n\nCheck it.\n"),
        Some("---\nname: review\n---\n\n# Review\n\nCheck it.\n".to_owned())
    );
    assert_eq!(
        duplicate_leading_title("# Review\r\n# Review\r\nCheck it.\r\n"),
        Some("# Review\r\nCheck it.\r\n".to_owned())
    );
    assert_eq!(duplicate_leading_title("# Review\n\nCheck it.\n"), None);
    assert_eq!(duplicate_leading_title("# Review\n\n## Review\n"), None);
    assert_eq!(duplicate_leading_title("# Review\n\n# Other\n"), None);
    assert_eq!(
        duplicate_leading_title("Intro\n\n# Review\n# Review\n"),
        None
    );
    assert_eq!(duplicate_leading_title(""), None);
}

#[test]
fn detail_content_preview_is_bounded_at_a_utf8_boundary() {
    let short = "small content";
    assert_eq!(detail_content_preview(short), (short.to_owned(), false));

    let prefix = "a".repeat(DETAIL_CONTENT_PREVIEW_BYTES - 1);
    let content = format!("{prefix}🙂tail");
    let (preview, truncated) = detail_content_preview(&content);
    assert!(truncated);
    assert!(preview.starts_with(&prefix));
    assert!(preview.ends_with("[Preview truncated at 64 KiB]"));
}

#[test]
fn a_shared_file_needs_attention_once_and_a_built_in_copy_says_so() {
    use domain::harness::HarnessId::{ClaudeCode, Codex, Cursor, OpenCode};
    let fact = |harness, path: &str, status| InstallationFact {
        harness,
        place: "All projects".into(),
        path: path.into(),
        status,
        target_id: None,
    };
    // The imagegen copies: Cursor also reads the Claude, Codex, and shared folders.
    let facts = [
        fact(ClaudeCode, "~/.claude/skills/imagegen", None),
        fact(Codex, "~/.codex/skills/.system/imagegen", None),
        fact(Codex, "~/.agents/skills/imagegen", None),
        fact(Cursor, "~/.cursor/skills/imagegen", None),
        fact(
            Cursor,
            "~/.claude/skills/imagegen/SKILL.md",
            Some("Needs review"),
        ),
        fact(Cursor, "~/.agents/skills/imagegen", None),
        fact(OpenCode, "~/.config/opencode/skills/imagegen", None),
    ];

    assert_eq!(
        attention_locations(&facts, &[], None)
            .iter()
            .map(attention_text)
            .collect::<Vec<_>>(),
        ["Claude Code, Cursor: Needs review"]
    );
    assert_eq!(
        built_in_locations(&facts)
            .iter()
            .map(built_in_text)
            .collect::<Vec<_>>(),
        ["Codex ships its own copy; edits there may be replaced"]
    );
}

/// A detail for an Instruction whose Claude Code user Target's `CLAUDE.md` is taken.
fn taken_detail() -> engine::read_models::ResourceDetail {
    let mut detail = desktop_app::resource_test_support::test_resource_detail(
        "resource-1",
        "revision",
        "Read me",
    );
    detail.targets = vec![domain::installation::HarnessTarget {
        id: desktop_app::test_id("claude-code:user:user"),
        harness: domain::harness::HarnessId::ClaudeCode,
        scope: domain::resource::Scope::User,
        label: "User".into(),
        root_path: "/home".into(),
        install_roots: domain::installation::ResourceInstallRoots::default(),
        project_id: None,
        available: true,
    }];
    detail.taken_instruction_files = vec![engine::read_models::TakenInstructionFile {
        target_id: "claude-code:user:user".into(),
        file_name: "CLAUDE.md".into(),
    }];
    detail
}

#[test]
fn a_taken_instruction_file_is_one_line() {
    assert_eq!(
        taken_file_lines(&taken_detail()),
        ["Claude Code already has a CLAUDE.md"]
    );
    let mut free = taken_detail();
    free.taken_instruction_files.clear();
    assert!(taken_file_lines(&free).is_empty());
}

#[test]
fn an_instruction_override_is_one_line() {
    let mut detail = taken_detail();
    detail.taken_instruction_files.clear();
    detail.targets[0].id = desktop_app::test_id("codex:user:user");
    detail.targets[0].harness = domain::harness::HarnessId::Codex;
    detail.instruction_overrides = vec![engine::read_models::InstructionOverride {
        target_id: "codex:user:user".into(),
        file_name: harnesses::spec::spec(domain::harness::HarnessId::Codex)
            .instruction_user_override()
            .unwrap_or_default()
            .into(),
    }];
    assert_eq!(
        override_file_lines(&detail),
        ["Codex is using AGENTS.override.md instead"]
    );
    detail.instruction_overrides.clear();
    assert!(override_file_lines(&detail).is_empty());
}

#[test]
fn replace_and_keep_submit_their_own_mutations() {
    let detail = taken_detail();
    assert_eq!(
        taken_file_mutation(&detail, 0, TakenFileChoice::Replace),
        Some(engine::mutations::LibraryMutation::ReplaceInstructionFile {
            resource_id: desktop_app::test_id("resource-1"),
            target_id: "claude-code:user:user".into(),
        })
    );
    assert_eq!(
        taken_file_mutation(&detail, 0, TakenFileChoice::Keep),
        Some(engine::mutations::LibraryMutation::ExcludeTarget {
            resource_id: desktop_app::test_id("resource-1"),
            target_id: "claude-code:user:user".into(),
        })
    );
    assert_eq!(taken_file_mutation(&detail, 1, TakenFileChoice::Keep), None);
}

/// A Skill whose `~/.agents` copy (read by Codex and Cursor) could not be updated, and whose
/// Claude Code copy could not be read.
fn taken_copies_detail() -> engine::read_models::ResourceDetail {
    let mut detail = taken_detail();
    detail.taken_instruction_files.clear();
    let user_target = |id: &str, harness| domain::installation::HarnessTarget {
        id: desktop_app::test_id(id),
        harness,
        ..detail.targets[0].clone()
    };
    detail.targets = vec![
        user_target(
            "claude-code:user:user",
            domain::harness::HarnessId::ClaudeCode,
        ),
        user_target("codex:user:user", domain::harness::HarnessId::Codex),
        user_target("cursor:user:user", domain::harness::HarnessId::Cursor),
    ];
    detail.taken_copies = vec![
        engine::read_models::TakenCopy {
            target_ids: vec!["codex:user:user".into(), "cursor:user:user".into()],
            path: "/home/.agents/skills/review".into(),
            reason: engine::read_models::TakenCopyReason::CouldntUpdate(
                "the folder is read-only".into(),
            ),
            version: None,
        },
        engine::read_models::TakenCopy {
            target_ids: vec!["claude-code:user:user".into()],
            path: "/home/.claude/skills/review".into(),
            reason: engine::read_models::TakenCopyReason::Unreadable(
                "its frontmatter isn't valid".into(),
            ),
            version: None,
        },
    ];
    detail
}

#[test]
fn an_edited_copy_beside_a_plugin_names_the_plugin_and_offers_keep_mine_and_move_to_trash() {
    use engine::read_models::{TakenCopy, TakenCopyReason};
    let mut detail = taken_copies_detail();
    detail.taken_copies = vec![TakenCopy {
        target_ids: vec!["claude-code:user:user".into()],
        path: "/home/.claude/skills/kitling/skills/review".into(),
        reason: TakenCopyReason::EditedBesidePlugin {
            plugin: "cloudflare".into(),
            installation_id: "receipt-1".into(),
        },
        version: None,
    }];
    assert_eq!(
        taken_copy_lines(&detail),
        [
            "You edited Kitling's copy in Claude Code, and plugin cloudflare now gives Claude Code \
          this skill too."
        ]
    );
    assert_eq!(
        taken_copy_kinds(&detail),
        [TakenCopyKind::EditedBesidePlugin]
    );
    assert_eq!(
        taken_copy_keep_mutations(&detail, 0),
        [engine::mutations::LibraryMutation::ExcludeTarget {
            resource_id: detail.resource.id.clone(),
            target_id: "claude-code:user:user".into(),
        }],
        "Keep mine stops tracking the copy and leaves the file"
    );
    assert_eq!(
        edited_copy_trash_prompt("Claude Code", "cloudflare").0,
        "Move your edited copy in Claude Code to the Trash?"
    );
}

#[test]
fn residual_taken_copies_say_not_synced_and_keep_only_their_residual_actions() {
    use engine::read_models::{OtherResource, TakenCopy, TakenCopyReason};
    let mut detail = taken_copies_detail();
    let skill = desktop_app::test_id::<domain::identifiers::ResourceId>("skill-1");
    detail.taken_copies.push(TakenCopy {
        target_ids: vec!["claude-code:user:user".into()],
        path: "/home/.claude/skills/fix-lint".into(),
        reason: TakenCopyReason::NameInUse(OtherResource {
            resource_id: skill.clone(),
            name: "fix-lint".into(),
            kind: domain::resource::ResourceKind::Skill,
            is_duplicate: false,
        }),
        version: None,
    });
    detail.taken_copies.push(TakenCopy {
        target_ids: vec!["cursor:user:user".into()],
        path: "/repo/.cursor/skills/review".into(),
        reason: TakenCopyReason::UntrustedProject {
            project_id: "project-1".into(),
            project: "comfy-app".into(),
        },
        version: None,
    });
    assert_eq!(
        taken_copy_lines(&detail),
        [
            "Not synced: couldn't update the copy Codex and Cursor read",
            "Not synced: Claude Code's copy can't be read (its frontmatter isn't valid).",
            "Not synced: the skill “fix-lint” already uses this name in Claude Code",
            "Not synced: review comfy-app to sync its copy.",
        ]
    );
    assert_eq!(
        taken_copy_kinds(&detail),
        [
            TakenCopyKind::CouldntUpdate,
            TakenCopyKind::Unreadable,
            TakenCopyKind::NameInUse,
            TakenCopyKind::UntrustedProject,
        ]
    );
    assert_eq!(
        taken_copy_reasons(&detail),
        [Some("the folder is read-only".to_owned()), None, None, None]
    );
    assert_eq!(taken_copy_holders(&detail), [None, None, Some(skill), None]);
    assert_eq!(taken_copy_project(&detail, 3).as_deref(), Some("project-1"));
    assert_eq!(
        taken_copy_keep_mutations(&detail, 2),
        [engine::mutations::LibraryMutation::ExcludeTarget {
            resource_id: desktop_app::test_id("resource-1"),
            target_id: "claude-code:user:user".into(),
        }]
    );
    assert!(taken_copy_keep_mutations(&detail, 99).is_empty());
}

#[test]
fn a_failed_delivery_choice_says_what_and_why() {
    let resource_id = desktop_app::test_id::<domain::identifiers::ResourceId>("resource-1");
    let sync = engine::mutations::LibraryMutation::SyncCopies {
        resource_id: resource_id.clone(),
        target_ids: vec!["claude-code:user:user".into()],
    };
    let keep = engine::mutations::LibraryMutation::ExcludeTarget {
        resource_id,
        target_id: "claude-code:user:user".into(),
    };
    assert_eq!(
        delivery_choice_failed(&sync, "the skill “fix-lint” already uses this name there"),
        "Couldn’t sync the copy: the skill “fix-lint” already uses this name there."
    );
    assert_eq!(
        delivery_choice_failed(&sync, "the copy could not be read."),
        "Couldn’t sync the copy: the copy could not be read."
    );
    assert_eq!(
        delivery_choice_failed(&keep, ""),
        "Couldn’t keep their copy. Try again."
    );
}

#[test]
fn the_off_fact_says_where_a_copy_was_left() {
    use domain::harness::HarnessId;
    let mut detail = desktop_app::resource_test_support::test_resource_detail(
        "resource-1",
        "revision",
        "Read me",
    );
    assert_eq!(
        off_fact(&detail),
        None,
        "a Resource that is on has no Off line"
    );
    detail.off = true;
    assert_eq!(off_fact(&detail).as_deref(), Some("In your Library only"));

    let changed = InstallationReceipt {
        target_id: desktop_app::test_id("cursor:user:user"),
        installed_at: String::new(),
        ..test_receipt(
            "installation-1",
            HarnessId::Cursor,
            "/native/.cursor/skills/review",
            InstallationStatus::Modified,
        )
    };
    detail.installation_receipts = vec![changed.clone()];
    assert_eq!(
        off_fact(&detail).as_deref(),
        Some("Cursor still has your own copy")
    );
    detail.installation_receipts = vec![
        changed.clone(),
        domain::installation::InstallationReceipt {
            harness: HarnessId::ClaudeCode,
            ..changed
        },
    ];
    assert_eq!(
        off_fact(&detail).as_deref(),
        Some("Cursor and Claude Code still have your own copies")
    );
}

#[test]
fn the_switch_reads_turn_on_once_off() {
    assert_eq!(turn_off_label(false), "Turn off");
    assert_eq!(turn_off_label(true), "Turn on");
}

#[test]
fn a_failed_turn_off_says_what_and_why() {
    assert_eq!(
        turn_off_failed(
            Switch::Off,
            &["Code Review".to_owned()],
            "the Library is read-only."
        ),
        "Couldn’t turn off Code Review: the Library is read-only."
    );
    assert_eq!(
        turn_off_failed(Switch::On, &["Code Review".to_owned()], " "),
        "Couldn’t turn on Code Review. Try again."
    );
}

#[test]
fn turning_off_several_names_them_or_counts_them() {
    assert_eq!(
        turned_off_notice(Switch::Off, &names(&["Code Review"])),
        "Turned off Code Review"
    );
    assert_eq!(
        turned_off_notice(Switch::On, &names(&["Code Review", "SQL Review"])),
        "Turned on Code Review and SQL Review"
    );
    assert_eq!(
        turned_off_notice(Switch::Off, &names(&["A", "B", "C"])),
        "Turned off 3 resources"
    );
}

#[test]
fn a_partial_turn_off_names_both_sides_once() {
    assert_eq!(
        turn_off_report(
            Switch::Off,
            &names(&["A", "B", "C"]),
            &names(&["House Rules"]),
            "Instructions can't be turned off"
        ),
        "Turned off 3 resources. Couldn’t turn off House Rules: Instructions can't be turned off."
    );
    assert_eq!(
        turn_off_report(Switch::On, &[], &names(&["A", "B"]), "gone"),
        "Couldn’t turn on A and B: gone."
    );
}

fn names(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

#[test]
fn follow_banners_say_why_updates_wait_and_offer_the_way_on() {
    use engine::upstream::{FollowState, PauseReason, WaitingBecause};
    assert_eq!(follow_banner(FollowState::Following, "grepika"), None);
    assert_eq!(
        follow_banner(FollowState::Paused(PauseReason::WentBack), "grepika"),
        Some(FollowBanner {
            title: "Updates paused",
            body: "You went back to an earlier version, so updates from grepika won't replace \
                   it."
            .to_owned(),
            use_update: false,
            resume: true,
            see_changes: false,
        })
    );
    assert_eq!(
        follow_banner(FollowState::Paused(PauseReason::Chosen), "grepika"),
        Some(FollowBanner {
            title: "Updates paused",
            body: "You paused updates from grepika.".to_owned(),
            use_update: false,
            resume: true,
            see_changes: false,
        })
    );
    assert_eq!(
        follow_banner(
            FollowState::UpdateWaiting(WaitingBecause::Edited),
            "grepika"
        ),
        Some(FollowBanner {
            title: "Update available",
            body: "grepika has an update. You've changed this skill, so it wasn't applied."
                .to_owned(),
            use_update: true,
            resume: false,
            see_changes: true,
        })
    );
    assert_eq!(
        follow_banner(
            FollowState::UpdateWaiting(WaitingBecause::Paused(PauseReason::WentBack)),
            "grepika"
        ),
        Some(FollowBanner {
            title: "Update available",
            body: "Updates are paused for this skill.".to_owned(),
            use_update: true,
            resume: true,
            see_changes: true,
        })
    );
    assert_eq!(
        follow_banner(
            FollowState::UpdateWaiting(WaitingBecause::Paused(PauseReason::Unfinished)),
            "grepika"
        ),
        Some(FollowBanner {
            title: "Update available",
            body: "grepika's update couldn't finish its check in Evals, so it wasn't applied."
                .to_owned(),
            use_update: true,
            resume: false,
            see_changes: true,
        })
    );
    assert_eq!(
        follow_banner(FollowState::Paused(PauseReason::Unfinished), "grepika"),
        Some(FollowBanner {
            title: "Updates paused",
            body: "An update from grepika couldn't finish its check, so it wasn't applied."
                .to_owned(),
            use_update: false,
            resume: true,
            see_changes: false,
        })
    );
}

#[test]
fn the_versions_fact_counts_versions_and_the_last_change() {
    assert_eq!(
        versions_fact(3, false, 0, "2m ago"),
        "3 versions, changed 2m ago"
    );
    assert_eq!(
        versions_fact(1, false, 0, "30m ago"),
        "1 version, added 30m ago"
    );
    assert_eq!(
        versions_fact(1, false, 1, "Dec 7"),
        "1 version and 1 saved copy, added Dec 7"
    );
    assert_eq!(
        versions_fact(2, false, 2, "2m ago"),
        "2 versions and 2 saved copies, changed 2m ago"
    );
    assert_eq!(
        versions_fact(32, true, 0, "yesterday"),
        "32+ versions, changed yesterday"
    );
    assert_eq!(
        versions_fact(32, true, 1, "yesterday"),
        "32+ versions and 1 saved copy, changed yesterday"
    );
}

#[test]
fn only_an_opening_title_that_repeats_the_name_is_left_out() {
    assert_eq!(
        without_repeated_title("\n# code review\r\n\nBody", "Code Review"),
        "Body"
    );
    assert_eq!(
        without_repeated_title("## Code Review\nBody", "Code Review"),
        "## Code Review\nBody"
    );
    assert_eq!(
        without_repeated_title("Intro\n# Code Review\n", "Code Review"),
        "Intro\n# Code Review\n"
    );
    assert_eq!(
        without_repeated_title("# Code Review\n", "Code Review"),
        "# Code Review\n",
        "a body that is only the title keeps it, rather than showing nothing"
    );
    assert_eq!(without_repeated_title("# \nBody", ""), "# \nBody");
}

#[test]
fn permissions_fact_distinguishes_strippable_and_unreadable_declined_permissions() {
    let mut detail = taken_copies_detail();
    assert_eq!(permissions_fact(&detail), None);

    detail.declined_permissions = vec![domain::trust::FileApproval {
        path: "ai-daily.md".into(),
        digest: "digest".into(),
        kind: domain::trust::ApprovalKind::Permissions,
    }];
    assert_eq!(
        permissions_fact(&detail),
        Some(PermissionsFact::AsksBeforeRunning)
    );
    assert_eq!(
        PermissionsFact::AsksBeforeRunning.text(),
        ASKS_BEFORE_RUNNING
    );

    detail.permissions_unreadable = true;
    assert_eq!(permissions_fact(&detail), Some(PermissionsFact::Unreadable));
    assert_eq!(PermissionsFact::Unreadable.text(), PERMISSIONS_UNREADABLE);
}

#[test]
fn a_cursor_line_for_a_claude_code_plugin_names_and_uninstalls_it_as_claude_codes() {
    let mut detail = provided_detail(&[(
        domain::harness::HarnessId::Cursor,
        InstallationStatus::InSync,
    )]);
    detail.targets.push(test_target(
        "target-Cursor",
        domain::harness::HarnessId::Cursor,
    ));
    detail.plugin_provided = vec![engine::read_models::PluginProvidedTarget {
        target_id: "target-Cursor".into(),
        plugin: "prompt-engineering".into(),
        marketplace_repository: None,
        plugin_id: Some("prompt-engineering@agentika-marketplace".into()),
        switch: None,
        from: Some(domain::harness::HarnessId::ClaudeCode),
    }];
    let [line] = plugin_lines(&detail, None, None)
        .try_into()
        .unwrap_or_else(|lines: Vec<PluginLine>| panic!("{lines:?}"));
    assert_eq!(
        line.reason,
        "Loaded from Claude Code’s prompt-engineering plugin."
    );
    assert_eq!(line.uninstall, Some(PluginUninstallState::Offered));
    assert_eq!(
        uninstall_plugin_prompt(
            "Claude Code",
            "prompt-engineering",
            "prompt-engineering@agentika-marketplace",
            &["Cursor"]
        )
        .1,
        "Claude Code stops loading every skill, agent and command in prompt-engineering, and its \
         hooks and MCP servers. Cursor loads Claude Code’s plugins, so it stops loading \
         prompt-engineering too. Kitling runs Claude Code’s own uninstall for \
         prompt-engineering@agentika-marketplace."
    );
}

#[test]
fn a_cursor_marketplace_plugin_line_says_cursor_may_load_it_and_offers_nothing() {
    let mut detail = provided_detail(&[]);
    detail.plugin_provided.clear();
    detail.targets.push(test_target(
        "target-Cursor",
        domain::harness::HarnessId::Cursor,
    ));
    detail.plugin_may_load = vec![engine::read_models::PluginLoad {
        harness: domain::harness::HarnessId::Cursor,
        plugin: "pstack".into(),
        plugin_id: None,
        switch: None,
        from: None,
        unconfirmed: true,
    }];
    let [line] = plugin_lines(&detail, None, None)
        .try_into()
        .unwrap_or_else(|lines: Vec<PluginLine>| panic!("{lines:?}"));
    assert_eq!(line.text, "Cursor’s pstack plugin may have one too");
    assert_eq!(
        line.reason,
        "Cursor may load a skill with this name from its pstack plugin. Only Cursor’s Plugins \
         settings can uninstall it."
    );
    assert!(line.maybe);
    assert_eq!(line.uninstall, None);
    assert_eq!(line.state, PluginLineState::Settled);
}

#[test]
fn available_harnesses_includes_present_receipts_sources_and_plugins_deduped_and_sorted() {
    use domain::harness::HarnessId;

    let mut detail = detail_with_copies(
        &[
            (HarnessId::Cursor, SourceStatus::InSync),
            (HarnessId::Gemini, SourceStatus::Missing),
            (HarnessId::Codex, SourceStatus::InSync),
        ],
        &[
            (HarnessId::Codex, InstallationStatus::InSync),
            (HarnessId::ClaudeCode, InstallationStatus::Modified),
            (HarnessId::OpenCode, InstallationStatus::Missing),
            (HarnessId::Kiro, InstallationStatus::NotInstalled),
        ],
    );
    detail
        .targets
        .push(test_target("target-amp", HarnessId::Amp));
    detail
        .targets
        .push(test_target("target-cursor", HarnessId::Cursor));
    detail.plugin_provided = vec![
        engine::read_models::PluginProvidedTarget {
            target_id: "target-amp".into(),
            plugin: "acme".into(),
            marketplace_repository: None,
            plugin_id: None,
            switch: None,
            from: None,
        },
        engine::read_models::PluginProvidedTarget {
            target_id: "target-cursor".into(),
            plugin: "acme".into(),
            marketplace_repository: None,
            plugin_id: None,
            switch: None,
            from: None,
        },
        engine::read_models::PluginProvidedTarget {
            target_id: "target-unknown".into(),
            plugin: "acme".into(),
            marketplace_repository: None,
            plugin_id: None,
            switch: None,
            from: None,
        },
    ];

    assert_eq!(
        available_harnesses(&detail),
        vec![
            HarnessId::Amp,
            HarnessId::ClaudeCode,
            HarnessId::Codex,
            HarnessId::Cursor,
        ]
    );
}

#[test]
fn available_harnesses_counts_a_harness_that_loads_another_harnesss_skills_folder() {
    use domain::harness::HarnessId;

    let mut detail =
        desktop_app::resource_test_support::test_resource_detail("resource-1", "revision", "Body");
    detail
        .targets
        .push(test_target("target-codex", HarnessId::Codex));
    detail.targets.push(test_target("target-pi", HarnessId::Pi));
    detail.installation_receipts = vec![test_receipt(
        "codex",
        HarnessId::Codex,
        "/installed",
        InstallationStatus::InSync,
    )];

    assert_eq!(
        available_harnesses(&detail),
        vec![HarnessId::Codex, HarnessId::Pi],
        "Pi keeps no copy of its own and loads the one Codex has"
    );
}

#[test]
fn available_harnesses_returns_empty_when_all_copies_are_missing_or_not_installed() {
    use domain::harness::HarnessId;

    let detail = detail_with_copies(
        &[(HarnessId::ClaudeCode, SourceStatus::Missing)],
        &[
            (HarnessId::Codex, InstallationStatus::Missing),
            (HarnessId::Cursor, InstallationStatus::NotInstalled),
        ],
    );
    assert!(available_harnesses(&detail).is_empty());
}

#[test]
fn link_lines_say_where_the_link_points_and_offer_only_removing_that_link() {
    use engine::read_models::{TakenCopy, TakenCopyReason};
    let mut detail = taken_copies_detail();
    detail.taken_copies = vec![
        TakenCopy {
            target_ids: vec!["codex:user:user".into()],
            path: "/home/.agents/skills/review".into(),
            reason: TakenCopyReason::BrokenLink {
                link: "~/.agents/skills/review".into(),
                points_to: "~/dev/skills/gone".into(),
            },
            version: None,
        },
        TakenCopy {
            target_ids: vec!["claude-code:user:user".into()],
            path: "/home/.claude/skills/review".into(),
            reason: TakenCopyReason::LinkOutside {
                points_to: "~/dev/skills/review".into(),
            },
            version: None,
        },
    ];
    assert_eq!(
        taken_copy_lines(&detail),
        [
            "Codex's link to ~/dev/skills/gone is broken.",
            "Claude Code's skills folder has a link to ~/dev/skills/review. Kitling doesn't \
             write through links.",
        ]
    );
    assert_eq!(
        taken_copy_kinds(&detail),
        [TakenCopyKind::BrokenLink, TakenCopyKind::LinkOutside]
    );
    assert_eq!(
        taken_copy_remove_link_mutation(&detail, 1),
        Some(engine::mutations::LibraryMutation::RemoveLink {
            resource_id: detail.resource.id.clone(),
            target_id: "claude-code:user:user".into(),
            points_to: "~/dev/skills/review".into(),
        })
    );

    assert_eq!(
        taken_copy_remove_link_mutation(&taken_copies_detail(), 0),
        None,
        "a line that is not a link offers no link removal"
    );
}

#[test]
fn a_taken_name_names_the_persons_copy_and_replace_takes_every_harness_reading_it() {
    use engine::read_models::{TakenCopy, TakenCopyReason};
    let mut detail = taken_copies_detail();
    detail.taken_copies = vec![TakenCopy {
        target_ids: vec!["codex:user:user".into(), "cursor:user:user".into()],
        path: "/home/.agents/skills/deploy".into(),
        reason: TakenCopyReason::NameTaken {
            path: "~/.agents/skills/deploy".into(),
        },
        version: None,
    }];
    assert_eq!(
        taken_copy_lines(&detail),
        ["Codex and Cursor have a different version"]
    );
    assert_eq!(taken_copy_kinds(&detail), [TakenCopyKind::NameTaken]);
    assert_eq!(
        saved_beside_another_version(&detail),
        Some((
            "Saved to your Library. Codex and Cursor weren’t updated.".to_owned(),
            0
        ))
    );
    assert_eq!(
        taken_copy_replace_mutation(&detail, 0),
        Some(engine::mutations::LibraryMutation::SyncCopies {
            resource_id: detail.resource.id.clone(),
            target_ids: vec!["codex:user:user".into(), "cursor:user:user".into()],
        })
    );
    assert_eq!(
        taken_copy_replace_mutation(&taken_copies_detail(), 0),
        None,
        "only the person's own copy is replaced from its line"
    );
}

#[test]
fn a_harness_reading_anothers_folder_is_said_to_load_the_skill_from_there() {
    let mut detail = taken_copies_detail();
    detail.also_loaded = vec![engine::read_models::AlsoLoaded {
        target_id: "cursor:user:user".into(),
        from: domain::harness::HarnessId::ClaudeCode,
    }];
    assert_eq!(
        also_loaded_lines(&detail),
        ["Cursor also loads this from Claude Code"]
    );
}

#[test]
fn a_long_harness_list_names_two_and_counts_the_others() {
    assert_eq!(
        super::some_harnesses(&["Codex", "Pi", "Cursor", "omp"]),
        "Codex, Pi and 2 others"
    );
    assert_eq!(
        super::some_harnesses(&["Codex", "Pi", "Cursor"]),
        "Codex, Pi and Cursor"
    );
}

fn copy_version(edited_at_ms: i64, library_changed_at_ms: i64) -> engine::read_models::CopyVersion {
    engine::read_models::CopyVersion {
        digest: "theirs".into(),
        edited_at_ms: Some(edited_at_ms),
        library_changed_at_ms: Some(library_changed_at_ms),
        can_use: true,
    }
}

#[test]
fn a_harness_version_is_offered_for_the_library_by_the_harnesses_names() {
    let mut detail = taken_copies_detail();
    detail.taken_copies = vec![engine::read_models::TakenCopy {
        target_ids: vec!["codex:user:user".into(), "cursor:user:user".into()],
        path: "/home/.agents/skills/deploy".into(),
        reason: engine::read_models::TakenCopyReason::NameTaken {
            path: "~/.agents/skills/deploy".into(),
        },
        version: Some(copy_version(0, 0)),
    }];
    assert_eq!(
        use_harness_version(&harness_list(&copy_harnesses(
            &detail,
            &detail.taken_copies[0]
        ))),
        "Use version from Codex and Cursor"
    );
    assert_eq!(
        taken_copy_use_mutation(&detail, 0),
        Some(engine::mutations::LibraryMutation::UseHarnessCopy {
            resource_id: detail.resource.id.clone(),
            target_id: "codex:user:user".into(),
            digest: "theirs".into(),
            expected_head_revision_id: detail.head_revision_id.clone(),
        })
    );
    if let Some(version) = &mut detail.taken_copies[0].version {
        version.can_use = false;
    }
    assert_eq!(
        taken_copy_use_mutation(&detail, 0),
        None,
        "another file format can't become the Library's"
    );
}

#[test]
fn a_side_leads_the_review_only_when_it_is_clearly_newer() {
    use domain::revision::RevisionOrigin;
    let edited = RevisionOrigin::EditedInKitling;
    let taken_in = RevisionOrigin::AdoptedFromSource { path: "~/x".into() };
    let minutes = |minutes: i64| minutes * 60_000;
    for (copy, library, origin, newer) in [
        (22, 0, &edited, Some(VersionSide::Harness)),
        (22, 0, &taken_in, Some(VersionSide::Harness)),
        (0, 22, &edited, Some(VersionSide::Library)),
        // Taken in then, from a file of unknown age.
        (0, 22, &taken_in, None),
        (5, 5, &edited, None),
    ] {
        assert_eq!(
            newer_side(&copy_version(minutes(copy), minutes(library)), Some(origin)),
            newer,
            "{copy} {library} {origin:?}"
        );
    }
    let mut unknown = copy_version(minutes(22), 0);
    unknown.edited_at_ms = None;
    assert_eq!(newer_side(&unknown, Some(&edited)), None);
}

#[test]
fn both_sides_of_a_review_say_when_they_changed() -> Result<(), Box<dyn std::error::Error>> {
    use chrono::TimeZone as _;
    use domain::revision::RevisionOrigin;
    let at = |hour, minute| {
        chrono::Local
            .with_ymd_and_hms(2026, 12, 31, hour, minute, 0)
            .single()
            .ok_or("no such time")
    };
    let version = copy_version(
        at(14, 24)?.timestamp_millis(),
        at(14, 2)?.timestamp_millis(),
    );
    let dates = |origin: RevisionOrigin| -> Result<_, Box<dyn std::error::Error>> {
        Ok(version_dates(&version, Some(&origin), at(18, 0)?).map(Option::unwrap_or_default))
    };
    assert_eq!(
        dates(RevisionOrigin::EditedInKitling)?,
        ["changed Dec 31, 14:02", "changed Dec 31, 14:24"]
    );
    assert_eq!(
        dates(RevisionOrigin::AdoptedFromSource { path: "~/x".into() })?,
        ["added Dec 31, 14:02", "changed Dec 31, 14:24"]
    );
    let ahead = copy_version(
        at(14, 24)?.timestamp_millis(),
        at(19, 0)?.timestamp_millis(),
    );
    assert_eq!(
        version_dates(&ahead, None, at(18, 0)?)[0].as_deref(),
        Some("changed Dec 31, 18:00"),
        "a time ahead of the clock reads as now"
    );
    Ok(())
}
