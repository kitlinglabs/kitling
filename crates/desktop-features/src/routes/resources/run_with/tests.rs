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

/// Kitling delivered the Resource to `harness` at user scope, with the prefix `kitling` on.
fn deliver(detail: &mut ResourceDetail, harness: HarnessId) {
    let id = harness.wire_value().to_owned();
    let mut target = test_target(&format!("target-{id}"), harness);
    target.install_roots.name_prefix = Some("kitling".to_owned());
    detail.targets.push(target);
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
fn an_own_skill_shows_claude_codes_command_then_the_name_every_other_harness_types() {
    let mut detail = detail(ResourceKind::Skill, "zoom-out", None);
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
                "/kitling:zoom-out",
                "Claude Code",
                "Copy the Claude Code command"
            ),
            (
                "kitling-zoom-out",
                "Other harnesses",
                "Copy the name for other harnesses"
            ),
        ]
    );
    assert_eq!(
        run_with.hint.as_deref(),
        Some(
            "Type $kitling-zoom-out in Codex, /kitling-zoom-out in Cursor, @kitling-zoom-out in \
             OpenCode, /skill:kitling-zoom-out in Pi and omp. Amp loads it automatically."
        )
    );
}

#[test]
fn the_hint_names_only_the_harnesses_the_skill_is_delivered_to() {
    let mut detail = detail(ResourceKind::Skill, "zoom-out", None);
    deliver(&mut detail, HarnessId::ClaudeCode);
    deliver(&mut detail, HarnessId::Codex);
    assert_eq!(
        run(&detail).hint.as_deref(),
        Some("Type $kitling-zoom-out in Codex.")
    );
    let mut automatic = self::detail(ResourceKind::Skill, "zoom-out", None);
    deliver(&mut automatic, HarnessId::Amp);
    assert_eq!(
        run(&automatic).hint.as_deref(),
        Some("Amp loads it automatically.")
    );
}

/// Pi reads `~/.agents/skills`, so while Codex delivers there Pi's Target holds no copy of its
/// own: Pi still runs the Skill, by the name Codex's copy has.
#[test]
fn a_harness_reading_another_harnesss_skills_folder_is_named_in_the_hint() {
    let mut detail = detail(ResourceKind::Skill, "zoom-out", None);
    deliver(&mut detail, HarnessId::ClaudeCode);
    deliver(&mut detail, HarnessId::Codex);
    let mut pi = test_target("target-pi", HarnessId::Pi);
    pi.install_roots.name_prefix = Some("kitling".to_owned());
    detail.targets.push(pi);
    assert_eq!(
        run(&detail).hint.as_deref(),
        Some("Type $kitling-zoom-out in Codex, /skill:kitling-zoom-out in Pi.")
    );
}

#[test]
fn a_skill_claude_code_gets_from_its_own_plugin_is_run_from_that_plugin() {
    let mut detail = detail(ResourceKind::Skill, "agents-sdk", Some("cloudflare"));
    from_plugin(&mut detail, HarnessId::ClaudeCode, "cloudflare");
    deliver(&mut detail, HarnessId::Codex);
    let run_with = run(&detail);
    assert_eq!(
        lines(&run_with),
        [
            (
                "/cloudflare:agents-sdk",
                "Claude Code, from plugin cloudflare",
                "Copy the Claude Code command"
            ),
            (
                "cloudflare-agents-sdk",
                "Other harnesses",
                "Copy the name for other harnesses"
            ),
        ]
    );
    assert_eq!(
        run_with.hint.as_deref(),
        Some("Type $cloudflare-agents-sdk in Codex.")
    );
}

#[test]
fn a_plugin_item_kitling_delivers_to_claude_code_keeps_its_plugins_name_in_kitlings_plugin() {
    let mut detail = detail(ResourceKind::Skill, "wrangler", Some("cloudflare"));
    deliver(&mut detail, HarnessId::ClaudeCode);
    deliver(&mut detail, HarnessId::Cursor);
    assert_eq!(
        lines(&run(&detail)),
        [
            (
                "/kitling:cloudflare-wrangler",
                "Claude Code",
                "Copy the Claude Code command"
            ),
            (
                "cloudflare-wrangler",
                "Other harnesses",
                "Copy the name for other harnesses"
            ),
        ]
    );
}

#[test]
fn a_skill_not_in_claude_code_has_no_claude_code_line_and_one_only_there_has_no_second() {
    let mut elsewhere = detail(ResourceKind::Skill, "review", None);
    deliver(&mut elsewhere, HarnessId::Codex);
    assert_eq!(
        lines(&run(&elsewhere)),
        [(
            "kitling-review",
            "Other harnesses",
            "Copy the name for other harnesses"
        )]
    );

    let mut only_claude = detail(ResourceKind::Skill, "review", None);
    deliver(&mut only_claude, HarnessId::ClaudeCode);
    let run_with = run(&only_claude);
    assert_eq!(
        lines(&run_with),
        [(
            "/kitling:review",
            "Claude Code",
            "Copy the Claude Code command"
        )]
    );
    assert_eq!(run_with.hint, None, "no other harness to explain");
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
        [
            (
                "kitling:docs-writer",
                "Claude Code",
                "Copy the Claude Code agent name"
            ),
            (
                "kitling-docs-writer",
                "Codex and Cursor",
                "Copy the agent name for Codex and Cursor"
            ),
        ]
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
        [
            (
                "/kitling:summarize-diff",
                "Claude Code",
                "Copy the Claude Code command"
            ),
            (
                "/kitling-summarize-diff",
                "Cursor, Pi and omp",
                "Copy the command for Cursor, Pi and omp"
            ),
        ]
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
        target.install_roots.name_prefix = None;
    }
    assert_eq!(
        lines(&run(&detail)),
        [
            (
                "/deploy",
                "Claude Code, in ember",
                "Copy the Claude Code command"
            ),
            (
                "deploy",
                "Other harnesses, in ember",
                "Copy the name for other harnesses"
            ),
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
        [("/review", "Claude Code", "Copy the Claude Code command")]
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
    let prefix = Some("kitling");
    assert_eq!(
        row_delivered_name(Skill, "review", None, prefix, &[]).as_deref(),
        Some("kitling-review")
    );
    assert_eq!(
        row_delivered_name(Skill, "review", None, Some("af"), &[]).as_deref(),
        Some("af-review")
    );
    assert_eq!(
        row_delivered_name(Skill, "agents-sdk", Some("cloudflare"), prefix, &[]).as_deref(),
        Some("cloudflare-agents-sdk"),
        "a plugin item keeps its plugin's name"
    );
    assert_eq!(
        row_delivered_name(Command, "deploy", None, prefix, &[]).as_deref(),
        Some("/kitling-deploy")
    );
    assert_eq!(
        row_delivered_name(Agent, "docs-writer", None, prefix, &[]).as_deref(),
        Some("kitling-docs-writer")
    );
    assert_eq!(
        row_delivered_name(Skill, "deploy", None, None, &[]).as_deref(),
        Some("deploy"),
        "a Project's own item"
    );
    assert_eq!(
        row_delivered_name(Instruction, "claude", None, prefix, &[]),
        None
    );
}

#[test]
fn a_list_row_names_the_persons_folder_when_harnesses_load_only_that() {
    use HarnessId::{ClaudeCode, Codex, Cursor, Pi};
    let loaded = |names: &[(HarnessId, &str)]| {
        names
            .iter()
            .map(|(harness, name)| (*harness, format!("/home/.agents/skills/{name}")))
            .collect::<Vec<_>>()
    };
    let row = |names: &[(HarnessId, &str)]| {
        row_delivered_name(
            ResourceKind::Skill,
            "agents-sdk",
            None,
            Some("kitling"),
            &loaded(names),
        )
    };
    assert_eq!(
        row(&[
            (ClaudeCode, "agents-sdk"),
            (Codex, "agents-sdk"),
            (Pi, "agents-sdk")
        ])
        .as_deref(),
        Some("agents-sdk"),
        "their folder put back serves every harness but Claude Code's namespace"
    );
    assert_eq!(
        row(&[(Codex, "agents-sdk"), (Cursor, "kitling-agents-sdk")]).as_deref(),
        Some("kitling-agents-sdk"),
        "while any other harness holds Kitling's copy, its name"
    );
    assert_eq!(
        row(&[(ClaudeCode, "agents-sdk")]).as_deref(),
        Some("kitling-agents-sdk"),
        "delivered nowhere else yet: the name Kitling delivers it under"
    );
}

#[test]
fn a_list_rows_copy_invocation_copies_claude_codes_command() {
    use ResourceKind::{Agent, Command, Instruction, Skill};
    assert_eq!(
        row_claude_command(Skill, "review", None, false, "af").as_deref(),
        Some("/af:review")
    );
    assert_eq!(
        row_claude_command(Skill, "agents-sdk", Some("cloudflare"), true, "kitling").as_deref(),
        Some("/cloudflare:agents-sdk")
    );
    assert_eq!(
        row_claude_command(Skill, "wrangler", Some("cloudflare"), false, "kitling").as_deref(),
        Some("/kitling:cloudflare-wrangler")
    );
    assert_eq!(
        row_claude_command(Command, "deploy", None, false, "kitling").as_deref(),
        Some("/kitling:deploy")
    );
    assert_eq!(
        row_claude_command(Agent, "docs-writer", None, false, "kitling").as_deref(),
        Some("kitling:docs-writer")
    );
    assert_eq!(
        row_claude_command(Instruction, "claude", None, false, "kitling"),
        None
    );
}
