use super::{
    AGENT_HINT, AGENT_NAME, RUN_WITH, RunWith, row_claude_command, row_delivered_name, run_with,
};
use desktop_app::resource_test_support::{test_receipt, test_resource_detail, test_target};
use domain::harness::HarnessId;
use domain::installation::InstallationStatus;
use domain::resource::{ResourceKind, Scope};
use engine::read_models::{PluginProvidedTarget, ResourceDetail};

fn detail(kind: ResourceKind, slug: &str, plugin: Option<&str>) -> ResourceDetail {
    let mut detail = test_resource_detail("resource-1", "revision", "Body");
    let mut fields = (*detail.resource).clone();
    fields.kind = kind;
    fields.slug = domain::identifiers::ResourceSlug::try_new(slug.to_owned())
        .unwrap_or_else(|error| panic!("{error}"));
    detail.resource = domain::resource::Resource::try_from_fields(fields)
        .unwrap_or_else(|error| panic!("test resource should be valid: {error}"))
        .with_plugin(plugin.map(str::to_owned));
    detail
}

/// Kitling delivered the Resource to `harness` at user scope.
fn deliver(detail: &mut ResourceDetail, harness: HarnessId) {
    let id = harness.wire_value().to_owned();
    detail
        .targets
        .push(test_target(&format!("target-{id}"), harness));
    detail.installation_receipts.push(test_receipt(
        &id,
        harness,
        "/installed",
        InstallationStatus::InSync,
    ));
}

/// `harness` loads the Resource from the marketplace plugin `plugin` itself.
fn from_plugin(detail: &mut ResourceDetail, harness: HarnessId, plugin: &str) {
    let id = format!("target-{}", harness.wire_value());
    detail.targets.push(test_target(&id, harness));
    detail.plugin_provided.push(PluginProvidedTarget {
        target_id: id,
        plugin: plugin.to_owned(),
        marketplace_repository: None,
        plugin_id: None,
        switch: None,
        from: None,
    });
}

/// Each line as (what to type, who takes it, the copy button's name).
fn lines(run_with: &RunWith) -> Vec<(&str, &str, &str)> {
    run_with
        .lines
        .iter()
        .map(|line| (&*line.text, &*line.who, &*line.copy_label))
        .collect()
}

fn run(detail: &ResourceDetail) -> RunWith {
    run_with(detail).unwrap_or_else(|| panic!("a {:?} has a Run with row", detail.resource.kind))
}

#[test]
fn a_skill_shows_exactly_what_each_harness_takes() {
    let mut detail = detail(ResourceKind::Skill, "deploy", None);
    for harness in [
        HarnessId::Omp,
        HarnessId::ClaudeCode,
        HarnessId::OpenCode,
        HarnessId::Pi,
        HarnessId::Amp,
        HarnessId::Cursor,
        HarnessId::Codex,
    ] {
        deliver(&mut detail, harness);
    }
    let run_with = run(&detail);
    assert_eq!(run_with.label, RUN_WITH);
    assert_eq!(
        lines(&run_with),
        [
            (
                "/deploy",
                "Claude Code and Cursor",
                "Copy the command for Claude Code and Cursor"
            ),
            ("$deploy", "Codex", "Copy the command for Codex"),
            ("@deploy", "OpenCode", "Copy the command for OpenCode"),
            (
                "/skill:deploy",
                "Pi and omp",
                "Copy the command for Pi and omp"
            ),
        ]
    );
    assert_eq!(
        run_with.hint.as_deref(),
        Some("Amp loads it automatically.")
    );
}

#[test]
fn a_skill_no_harness_runs_by_hand_shows_its_name() {
    let mut detail = detail(ResourceKind::Skill, "deploy", None);
    deliver(&mut detail, HarnessId::Amp);
    let run_with = run(&detail);
    assert_eq!(
        lines(&run_with),
        [("deploy", "Amp", "Copy the command for Amp")]
    );
    assert_eq!(
        run_with.hint.as_deref(),
        Some("Amp loads it automatically.")
    );
}

/// Pi reads `~/.agents/skills`, so while Codex delivers there Pi's Target holds no copy of its
/// own: Pi still runs the Skill, by the name Codex's copy has.
#[test]
fn a_harness_reading_another_harnesss_skills_folder_has_its_line() {
    let mut detail = detail(ResourceKind::Skill, "deploy", None);
    deliver(&mut detail, HarnessId::Codex);
    detail.targets.push(test_target("target-pi", HarnessId::Pi));
    assert_eq!(
        lines(&run(&detail)),
        [
            ("$deploy", "Codex", "Copy the command for Codex"),
            ("/skill:deploy", "Pi", "Copy the command for Pi"),
        ]
    );
}

#[test]
fn a_skill_claude_code_gets_from_its_own_plugin_is_run_from_that_plugin() {
    let mut detail = detail(ResourceKind::Skill, "agents-sdk", Some("cloudflare"));
    from_plugin(&mut detail, HarnessId::ClaudeCode, "cloudflare");
    deliver(&mut detail, HarnessId::Codex);
    assert_eq!(
        lines(&run(&detail)),
        [
            (
                "/cloudflare:agents-sdk",
                "Claude Code, from plugin cloudflare",
                "Copy the command for Claude Code"
            ),
            (
                "$cloudflare-agents-sdk",
                "Codex",
                "Copy the command for Codex"
            ),
        ]
    );
}

#[test]
fn a_plugin_item_kitling_delivers_carries_its_plugins_name() {
    let mut detail = detail(ResourceKind::Skill, "review", Some("moonpay"));
    deliver(&mut detail, HarnessId::ClaudeCode);
    deliver(&mut detail, HarnessId::Codex);
    assert_eq!(
        lines(&run(&detail)),
        [
            (
                "/moonpay-review",
                "Claude Code",
                "Copy the command for Claude Code"
            ),
            ("$moonpay-review", "Codex", "Copy the command for Codex"),
        ]
    );
}

#[test]
fn a_resource_delivered_nowhere_has_no_lines() {
    let run_with = run(&detail(ResourceKind::Skill, "review", None));
    assert!(run_with.lines.is_empty());
    assert_eq!(run_with.hint, None);
    let mut missing = detail(ResourceKind::Command, "deploy", None);
    deliver(&mut missing, HarnessId::Codex);
    missing.installation_receipts[0].status = InstallationStatus::Missing;
    assert!(
        run(&missing).lines.is_empty(),
        "a missing copy runs nowhere"
    );
}

#[test]
fn an_agent_is_named_without_a_slash_and_says_how_it_is_used() {
    let mut detail = detail(ResourceKind::Agent, "docs-writer", None);
    for harness in [HarnessId::Cursor, HarnessId::ClaudeCode, HarnessId::Codex] {
        deliver(&mut detail, harness);
    }
    let run_with = run(&detail);
    assert_eq!(run_with.label, AGENT_NAME);
    assert_eq!(
        lines(&run_with),
        [(
            "docs-writer",
            "Claude Code, Codex and Cursor",
            "Copy the agent name for Claude Code, Codex and Cursor"
        ),]
    );
    assert_eq!(run_with.hint.as_deref(), Some(AGENT_HINT));
}

#[test]
fn a_command_is_typed_with_a_slash_everywhere() {
    let mut detail = detail(ResourceKind::Command, "summarize-diff", None);
    for harness in [
        HarnessId::Omp,
        HarnessId::ClaudeCode,
        HarnessId::Pi,
        HarnessId::Cursor,
    ] {
        deliver(&mut detail, harness);
    }
    let run_with = run(&detail);
    assert_eq!(run_with.label, RUN_WITH);
    assert_eq!(
        lines(&run_with),
        [(
            "/summarize-diff",
            "Claude Code, Cursor and 2 others",
            "Copy the command for Claude Code, Cursor and 2 others"
        ),]
    );
    assert_eq!(run_with.hint, None);
}

#[test]
fn a_projects_copies_keep_their_plain_name_and_say_which_project() {
    let mut detail = detail(ResourceKind::Skill, "deploy", None);
    detail.projects.push(domain::library::Project {
        id: "project-1".into(),
        name: "ember".into(),
        path: "/work/ember".into(),
        resource_ids: Vec::new(),
    });
    for harness in [HarnessId::ClaudeCode, HarnessId::Codex] {
        deliver(&mut detail, harness);
    }
    for target in &mut detail.targets {
        target.scope = Scope::Project;
        target.project_id = Some("project-1".into());
    }
    assert_eq!(
        lines(&run(&detail)),
        [
            (
                "/deploy",
                "Claude Code, in ember",
                "Copy the command for Claude Code"
            ),
            ("$deploy", "Codex, in ember", "Copy the command for Codex"),
        ]
    );
}

#[test]
fn the_persons_own_copy_runs_under_its_folders_name() {
    let mut detail = detail(ResourceKind::Skill, "review", None);
    let mut fields = (*detail.resource).clone();
    fields.sources = vec![domain::resource::NativeSourceRef {
        id: "source-1".into(),
        harness: HarnessId::ClaudeCode,
        scope: Scope::User,
        project_id: None,
        logical_path: "/home/.claude/skills/review/SKILL.md".into(),
        real_path: "/home/.claude/skills/review/SKILL.md".into(),
        format: domain::resource::RepresentationFormat::AgentSkill,
        adopted_digest: "bundle".into(),
        delivered_bundle_digest: None,
        status: domain::resource::SourceStatus::InSync,
        ownership: domain::resource::SourceOwnership::Uncommitted,
        approved_digest: None,
        observed_digest: None,
    }];
    detail.resource = domain::resource::Resource::try_from_fields(fields)
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(
        lines(&run(&detail)),
        [("/review", "Claude Code", "Copy the command for Claude Code")]
    );
}

#[test]
fn an_instruction_has_no_run_with_row() {
    let mut detail = detail(ResourceKind::Instruction, "claude", None);
    deliver(&mut detail, HarnessId::ClaudeCode);
    assert_eq!(run_with(&detail), None);
}

#[test]
fn a_list_row_shows_the_name_harnesses_get() {
    use ResourceKind::{Agent, Command, Instruction, Skill};
    for (kind, slug, plugin, name) in [
        (Skill, "review", None, Some("review")),
        (Skill, "review", Some("moonpay"), Some("moonpay-review")),
        (Command, "deploy", None, Some("/deploy")),
        (Agent, "docs-writer", None, Some("docs-writer")),
        (Instruction, "claude", None, None),
    ] {
        assert_eq!(
            row_delivered_name(kind, slug, plugin, &[]).as_deref(),
            name,
            "{kind:?} {slug} {plugin:?}"
        );
    }
}

#[test]
fn a_list_row_names_the_persons_folder_when_harnesses_load_only_that() {
    let row = |names: &[&str]| {
        let loaded = names
            .iter()
            .map(|name| (HarnessId::Codex, format!("/home/.agents/skills/{name}")))
            .collect::<Vec<_>>();
        row_delivered_name(ResourceKind::Skill, "agents-sdk", None, &loaded)
    };
    assert_eq!(row(&["my-agents"]).as_deref(), Some("my-agents"));
    assert_eq!(
        row(&["my-agents", "agents-sdk"]).as_deref(),
        Some("agents-sdk"),
        "while any harness has it by its own name, that name"
    );
}

#[test]
fn a_list_rows_copy_invocation_copies_claude_codes_command() {
    use ResourceKind::{Agent, Command, Instruction, Skill};
    for (kind, plugin, claude_has_plugin, command) in [
        (Skill, None, false, Some("/review")),
        (Skill, Some("moonpay"), true, Some("/moonpay:review")),
        (Skill, Some("moonpay"), false, Some("/moonpay-review")),
        (Command, None, false, Some("/review")),
        (Agent, None, false, Some("review")),
        (Instruction, None, false, None),
    ] {
        assert_eq!(
            row_claude_command(kind, "review", plugin, claude_has_plugin).as_deref(),
            command,
            "{kind:?} {plugin:?} {claude_has_plugin}"
        );
    }
}
