//! Kitling's own delivered copies are never adopted back, whichever Harness reads their folder.

use super::upstream::{
    Fixture, NOTES, install, install_plugin, plugin_kind, plugin_preview, snapshot,
};
use super::*;
use domain::discovery::DiscoveryCandidate;
use domain::resource::Resource;
use std::os::unix::fs::symlink;

fn home_with_every_reader() -> Result<tempfile::TempDir, Box<dyn Error>> {
    let home = tempdir()?;
    for root in [
        ".codex",
        ".cursor",
        ".pi/agent",
        ".dsh",
        ".agents",
        ".claude",
    ] {
        fs::create_dir_all(home.path().join(root))?;
    }
    Ok(home)
}

/// A fixture whose deliveries carry Kitling's prefix, `kitling`.
fn fixture_in(home: tempfile::TempDir) -> Result<Fixture, Box<dyn Error>> {
    let library = tempdir()?;
    // Resolved like a harness's paths, so a link's target compares with its plugin folder.
    let environment = installed_home_environment(&home.path().canonicalize()?);
    let coordinator = test_coordinator(SqliteLibraryBackend::new(
        library.path(),
        environment.clone(),
    ));
    coordinator.execute(LibraryCommand::ObservePlugins {
        generation: coordinator.current_generation()?,
    })?;
    Ok(Fixture {
        library,
        home,
        coordinator,
        environment,
    })
}

fn resources(fixture: &Fixture) -> Result<Vec<Resource>, Box<dyn Error>> {
    Ok(load_test_snapshot(fixture.library.path())?.resources)
}

fn resource_named(fixture: &Fixture, slug: &str) -> Result<Resource, Box<dyn Error>> {
    resources(fixture)?
        .into_iter()
        .find(|resource| resource.slug == slug)
        .ok_or_else(|| format!("no Resource {slug}").into())
}

fn deliver(
    fixture: &Fixture,
    resource: &Resource,
    harness: HarnessId,
) -> Result<(), Box<dyn Error>> {
    let mut snapshot = load_test_snapshot(fixture.library.path())?;
    apply_harness_inventory(&mut snapshot, &fixture.environment);
    let target = snapshot
        .targets
        .iter()
        .find(|target| target.harness == harness && target.scope == Scope::User)
        .ok_or_else(|| format!("no {harness:?} user Target"))?;
    let CommandResult::TargetInstallPlan { plan, .. } =
        fixture
            .coordinator
            .execute(LibraryCommand::PrepareInstallPlan {
                generation: fixture.coordinator.current_generation()?,
                resource_id: storage::test_support::test_id::<ResourceId>(resource.id.clone()),
                target_id: target.id.to_string(),
                expected_target_root: target
                    .install_root(resource.kind)
                    .to_string_lossy()
                    .into_owned(),
                precondition: current_precondition(&fixture.coordinator, &resource.id)?,
                targets: None,
            })?
    else {
        return Err("expected an install plan".into());
    };
    let plan = plan.into_plan();
    assert!(
        !plan.changes.is_empty(),
        "{harness:?} had nothing to install"
    );
    let installed = fixture.coordinator.mutate(LibraryMutation::Install {
        plan: Box::new(plan),
    })?;
    assert!(
        matches!(
            installed,
            CommandResult::Mutation {
                outcome: MutationOutcome::Installed { .. },
                ..
            }
        ),
        "{harness:?} delivery did not install"
    );
    Ok(())
}

fn observe(fixture: &Fixture) -> Result<Vec<DiscoveryCandidate>, Box<dyn Error>> {
    let (_, result) = fixture.coordinator.observe_sources()?;
    Ok(result
        .candidates
        .into_iter()
        .map(|candidate| candidate.candidate)
        .collect())
}

fn adopt(fixture: &Fixture, candidates: Vec<DiscoveryCandidate>) -> Result<(), Box<dyn Error>> {
    fixture
        .coordinator
        .mutate(LibraryMutation::AdoptNativeResources {
            candidates: candidates.into_boxed_slice(),
        })?;
    Ok(())
}

type Files<P> = Vec<(P, Vec<u8>)>;

fn tree(root: &Path) -> Result<Files<PathBuf>, Box<dyn Error>> {
    let mut files = Vec::new();
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(&folder)? {
            let path = entry?.path();
            if path.is_dir() {
                folders.push(path);
            } else {
                files.push((path.clone(), fs::read(&path)?));
            }
        }
    }
    files.sort();
    Ok(files)
}

fn assert_own_deliveries_stay_unadopted(
    fixture: &Fixture,
    slug: &str,
) -> Result<(), Box<dyn Error>> {
    let codex = format!("kitling-{slug}");
    assert_deliveries_named_stay_unadopted(fixture, slug, [&codex, slug])
}

/// Delivers the Skill `slug` to Codex and Claude Code, where it is named `[codex, claude]`, then
/// checks that scanning twice adopts nothing from those copies.
fn assert_deliveries_named_stay_unadopted(
    fixture: &Fixture,
    slug: &str,
    [codex, claude]: [&str; 2],
) -> Result<(), Box<dyn Error>> {
    let resource = resource_named(fixture, slug)?;
    deliver(fixture, &resource, HarnessId::Codex)?;
    deliver(fixture, &resource, HarnessId::ClaudeCode)?;
    let home = fixture.home.path().canonicalize()?;
    let delivered = [
        home.join(".agents/skills").join(codex),
        home.join(".claude/skills/kitling/skills").join(claude),
    ];
    for (copy, name) in delivered.iter().zip([codex, claude]) {
        let skill = fs::read_to_string(copy.join("SKILL.md"))
            .map_err(|error| format!("{copy:?} was not delivered: {error}"))?;
        assert!(
            skill.contains(&format!("\nname: {name}\n")),
            "{copy:?} is not named {name}: {skill}"
        );
    }
    let before = resources(fixture)?;

    for _ in 0..2 {
        let candidates = observe(fixture)?;
        let echoes = candidates
            .iter()
            .flat_map(|candidate| {
                candidate
                    .item
                    .locations
                    .iter()
                    .map(move |location| (candidate.item.status, location))
            })
            .filter(|(_, location)| {
                delivered
                    .iter()
                    .any(|copy| Path::new(&location.real_path) == copy.as_path())
            })
            .map(|(status, location)| (status, location.harness, location.logical_path.clone()))
            .collect::<Vec<_>>();
        assert_eq!(echoes, Vec::new(), "Kitling's own copies were found");
        adopt(fixture, candidates)?;
    }

    let after = resources(fixture)?;
    assert_eq!(
        after
            .iter()
            .map(|resource| &resource.slug)
            .collect::<Vec<_>>(),
        before
            .iter()
            .map(|resource| &resource.slug)
            .collect::<Vec<_>>(),
        "a Resource was adopted from Kitling's own copy"
    );
    assert_eq!(resource_named(fixture, slug)?.sources, resource.sources);
    Ok(())
}

#[test]
fn an_upstream_members_own_delivery_is_never_adopted_back() -> Result<(), Box<dyn Error>> {
    let fixture = fixture_in(home_with_every_reader()?)?;
    install(
        &fixture,
        &snapshot('a', &[("SKILL.md", NOTES, false)])?,
        &[],
    )?;
    assert_own_deliveries_stay_unadopted(&fixture, "release-notes")
}

#[test]
fn an_own_skill_is_delivered_as_kitling_and_never_adopted_back() -> Result<(), Box<dyn Error>> {
    let fixture = fixture_in(home_with_every_reader()?)?;
    ResourceAuthoring::default().create_resource(
        fixture.library.path(),
        skill_input("Agent browser", "# Drive a browser\n"),
    )?;
    assert_deliveries_named_stay_unadopted(
        &fixture,
        "agent-browser",
        ["kitling-agent-browser", "agent-browser"],
    )?;
    assert!(
        !fixture
            .home
            .path()
            .join(".agents/skills/agent-browser")
            .exists(),
        "nothing is written under the bare slug"
    );
    Ok(())
}

#[test]
fn a_plugin_skill_is_named_for_its_plugin_and_never_adopted_back() -> Result<(), Box<dyn Error>> {
    let fixture = fixture_in(home_with_every_reader()?)?;
    install_plugin_members(
        &fixture,
        &[(
            "skills/wrangler/SKILL.md",
            "---\nname: wrangler\ndescription: Deploys a Worker.\n---\n\nDeploy it.\n",
        )],
    )?;
    assert_eq!(
        resource_named(&fixture, "wrangler")?.plugin(),
        Some("release-tools"),
        "the Library reads the plugin a member follows"
    );
    assert_deliveries_named_stay_unadopted(
        &fixture,
        "wrangler",
        ["release-tools-wrangler", "release-tools-wrangler"],
    )
}

#[test]
fn a_resources_own_delivery_never_becomes_its_source() -> Result<(), Box<dyn Error>> {
    let fixture = fixture_in(home_with_every_reader()?)?;
    ResourceAuthoring::default().create_resource(
        fixture.library.path(),
        skill_input("Agent browser", "# Drive a browser\n"),
    )?;
    assert_own_deliveries_stay_unadopted(&fixture, "agent-browser")
}

#[test]
fn a_copy_of_a_delivered_copy_elsewhere_is_superseded() -> Result<(), Box<dyn Error>> {
    let fixture = fixture_in(home_with_every_reader()?)?;
    install(
        &fixture,
        &snapshot('a', &[("SKILL.md", NOTES, false)])?,
        &[],
    )?;
    let member = resource_named(&fixture, "release-notes")?;
    deliver(&fixture, &member, HarnessId::Codex)?;
    let home = fixture.home.path();
    let copy = home.join(".cursor/skills/kitling-release-notes");
    fs::create_dir_all(copy.parent().ok_or("no parent")?)?;
    let delivered = home.join(".agents/skills/kitling-release-notes");
    fs::create_dir_all(&copy)?;
    for (path, content) in tree(&delivered)? {
        let target = copy.join(path.strip_prefix(&delivered)?);
        fs::create_dir_all(target.parent().ok_or("no parent")?)?;
        fs::write(target, content)?;
    }

    let candidates = observe(&fixture)?;

    let found = candidates
        .iter()
        .filter(|candidate| {
            candidate.item.locations.iter().any(|location| {
                Path::new(&location.logical_path).ends_with(".cursor/skills/kitling-release-notes")
            })
        })
        .map(|candidate| {
            (
                candidate.item.status,
                candidate.item.linked_resource_id.clone(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        found,
        vec![(DiscoveryStatus::Superseded, Some(member.id.to_string()))]
    );
    let count = resources(&fixture)?.len();
    adopt(&fixture, candidates)?;
    assert_eq!(resources(&fixture)?.len(), count);
    Ok(())
}

#[test]
fn a_receiptless_copy_of_a_member_differing_only_by_invocation_policy_is_not_adopted()
-> Result<(), Box<dyn Error>> {
    let fixture = fixture_in(home_with_every_reader()?)?;
    install(
        &fixture,
        &snapshot('a', &[("SKILL.md", NOTES, false)])?,
        &[],
    )?;
    let count = resources(&fixture)?.len();
    let copy = fixture
        .home
        .path()
        .join(".claude/skills/kitling/skills/release-notes");
    fs::create_dir_all(copy.join("agents"))?;
    fs::write(
        copy.join("SKILL.md"),
        NOTES.replacen(
            "---\n# Notes",
            "autoinvoke: false\ndisable-model-invocation: true\n---\n# Notes",
            1,
        ),
    )?;
    fs::write(
        copy.join("agents/openai.yaml"),
        "policy:\n  allow_implicit_invocation: false\n",
    )?;

    let candidates = observe(&fixture)?;
    assert!(
        candidates.iter().any(|candidate| {
            candidate
                .item
                .locations
                .iter()
                .any(|location| Path::new(&location.real_path).ends_with("skills/release-notes"))
        }),
        "the copy was not found"
    );
    adopt(&fixture, candidates)?;

    let slugs = resources(&fixture)?
        .into_iter()
        .map(|resource| resource.slug.to_string())
        .collect::<Vec<_>>();
    assert!(
        !slugs.iter().any(|slug| slug == "release-notes-2"),
        "the copy became a second Resource: {slugs:?}"
    );
    assert_eq!(slugs.len(), count);
    Ok(())
}

fn codex_render(name: &str, content: &str) -> Result<Files<String>, Box<dyn Error>> {
    let scratch = fixture_in(home_with_every_reader()?)?;
    let resource = ResourceAuthoring::default()
        .create_resource(scratch.library.path(), skill_input(name, content))?;
    deliver(&scratch, &resource, HarnessId::Codex)?;
    let delivered = scratch
        .home
        .path()
        .join(".agents/skills")
        .join(format!("kitling-{}", resource.slug));
    tree(&delivered)?
        .into_iter()
        .map(|(path, content)| {
            Ok((
                path.strip_prefix(&delivered)?
                    .to_string_lossy()
                    .into_owned(),
                content,
            ))
        })
        .collect()
}

#[test]
fn an_echo_of_a_delivery_leaves_and_keeps_the_copy_it_came_from() -> Result<(), Box<dyn Error>> {
    let fixture = fixture_in(home_with_every_reader()?)?;
    let home = fixture.home.path().to_path_buf();
    let rendered = codex_render("Agent browser", "# Drive a browser\n")?;
    let authoring = ResourceAuthoring::default();
    let original = authoring.create_resource(
        fixture.library.path(),
        skill_input("Agent browser", "# Drive a browser\n"),
    )?;
    let delivered = home.join(".agents/skills/kitling-agent-browser");
    let echo = authoring.adopt_native_resource(
        fixture.library.path(),
        storage::authoring::AdoptedResourceInput {
            invocation_policy: original.invocation_policy,
            instruction: None,
            name: "Agent browser echo".into(),
            description: original.description.clone(),
            kind: ResourceKind::Skill,
            format: domain::resource::RepresentationFormat::AgentSkill,
            entrypoint_path: "SKILL.md".into(),
            files: rendered
                .iter()
                .map(|(path, content)| storage::authoring::AdoptedResourceFile {
                    relative_path: path.clone(),
                    content: content.clone(),
                    executable: false,
                    media_type: "text/markdown".into(),
                })
                .collect(),
            sources: vec![source_ref(
                "cursor-echo",
                HarnessId::Cursor,
                &delivered.to_string_lossy(),
            )],
            linked_resource_id: None,
            delivered_command_harness: None,
            declared: domain::discovery::DeclaredMetadata::default(),
        },
    )?;
    assert_ne!(echo.id, original.id);
    deliver(&fixture, &original, HarnessId::Codex)?;
    deliver(
        &fixture,
        &resource_named(&fixture, &echo.slug)?,
        HarnessId::Codex,
    )?;
    let echo_copy = home
        .join(".agents/skills")
        .join(format!("kitling-{}", echo.slug));
    assert!(echo_copy.join("SKILL.md").is_file());
    let link = home.join(".pi/agent/skills/kitling-agent-browser");
    fs::create_dir_all(link.parent().ok_or("no parent")?)?;
    symlink(&delivered, &link)?;
    let original_bytes = tree(&delivered)?;

    observe(&fixture)?;

    let slugs = resources(&fixture)?
        .into_iter()
        .map(|resource| resource.slug.to_string())
        .collect::<Vec<_>>();
    assert_eq!(slugs, vec!["agent-browser".to_owned()]);
    assert!(!echo_copy.exists(), "the echo's own delivery stayed");
    assert_eq!(tree(&delivered)?, original_bytes);
    assert_eq!(fs::read_link(&link)?, delivered);
    assert!(
        load_test_snapshot(fixture.library.path())?
            .installation_receipts
            .iter()
            .all(|receipt| receipt.resource_id == original.id)
    );
    Ok(())
}

fn linked_into_marketplace(home: &Path) -> Result<(PathBuf, PathBuf), Box<dyn Error>> {
    let target = home.join(".claude/plugins/marketplaces/m/plugins/p/skills/socratic-reasoning");
    fs::create_dir_all(&target)?;
    fs::write(
        target.join("SKILL.md"),
        skill_md("socratic-reasoning", "Ask before answering", "Ask"),
    )?;
    let link = home.join(".agents/skills/socratic-reasoning");
    fs::create_dir_all(link.parent().ok_or("no parent")?)?;
    symlink(&target, &link)?;
    Ok((link, target))
}

#[test]
fn deleting_through_a_link_outside_kitlings_folders_removes_only_the_link()
-> Result<(), Box<dyn Error>> {
    let fixture = fixture_in(home_with_every_reader()?)?;
    let (link, target) = linked_into_marketplace(fixture.home.path())?;
    let target_bytes = tree(&target)?;
    adopt(&fixture, observe(&fixture)?)?;
    let resource = resource_named(&fixture, "socratic-reasoning")?;
    assert_ne!(
        resource.sources,
        [] as [domain::resource::NativeSourceRef; 0]
    );

    let CommandResult::ResourceDeletionPlan { plan, .. } =
        fixture
            .coordinator
            .execute(LibraryCommand::PrepareResourceDeletion {
                generation: fixture.coordinator.current_generation()?,
                resource_id: storage::test_support::test_id::<ResourceId>(resource.id.clone()),
                precondition: current_precondition(&fixture.coordinator, &resource.id)?,
            })?
    else {
        return Err("deletion plan did not complete".into());
    };
    let physical = target.canonicalize()?.to_string_lossy().into_owned();
    assert!(
        plan.artifacts
            .iter()
            .all(|artifact| artifact.display_path != physical),
        "the plan offers to remove the plugin's files: {:#?}",
        plan.artifacts
    );
    assert!(plan.is_executable(), "{:#?}", plan.artifacts);
    fixture
        .coordinator
        .mutate(LibraryMutation::DeleteResource {
            plan: Box::new(plan),
        })?;

    let link_left = fs::symlink_metadata(&link);
    assert!(
        matches!(&link_left, Err(error) if error.kind() == std::io::ErrorKind::NotFound),
        "the link stayed: {link_left:?}"
    );
    assert_eq!(tree(&target)?, target_bytes);
    Ok(())
}

#[test]
fn a_resource_with_a_linked_copy_cannot_be_replaced() -> Result<(), Box<dyn Error>> {
    let fixture = fixture_in(home_with_every_reader()?)?;
    let (link, target) = linked_into_marketplace(fixture.home.path())?;
    adopt(&fixture, observe(&fixture)?)?;
    let resource = resource_named(&fixture, "socratic-reasoning")?;
    let backend = SqliteLibraryBackend::new(fixture.library.path(), fixture.environment.clone());

    let refusal = backend.copy_in_the_way(&storage::test_support::test_id(resource.id.clone()))?;

    assert!(
        matches!(
            refusal,
            Some(engine::install_preview::NotReplaceable::Linked(_))
        ),
        "{refusal:?}"
    );
    assert_eq!(fs::read_link(&link)?, target);
    Ok(())
}

fn install_plugin_members(fixture: &Fixture, files: &[(&str, &str)]) -> Result<(), Box<dyn Error>> {
    let kind = plugin_kind("plugins/kit", None)?;
    let mut all = vec![(
        ".claude-plugin/plugin.json",
        r#"{"name": "kit", "version": "1.0.0"}"#,
        false,
    )];
    all.extend(files.iter().map(|(path, content)| (*path, *content, false)));
    let snap = snapshot('a', &all)?;
    let preview = plugin_preview(fixture, &kind, &snap)?;
    let members = engine::one_click::one_click_members(
        &preview,
        &engine::one_click::InstallChoices {
            allow_permissions: true,
            ..engine::one_click::InstallChoices::default()
        },
    )?;
    let reviewed = engine::upstream::ReviewedUpstream {
        kind: kind.clone(),
        base_pin: None,
        commit: snap.commit.clone(),
        upstream_digest: snap.upstream_digest.clone(),
        members,
        request_id: None,
        project_id: None,
        origin: engine::upstream::InstallOrigin::Reviewed,
    };
    install_plugin(fixture, &kind, &snap, reviewed)?;
    Ok(())
}

#[test]
fn a_receiptless_plugin_copy_of_an_upstream_command_is_not_adopted_as_a_skill()
-> Result<(), Box<dyn Error>> {
    let fixture = fixture_in(home_with_every_reader()?)?;
    let command_doc = "---\ndescription: Display Stripe test cards\n---\n\nShow test cards.\n";
    install_plugin_members(&fixture, &[("commands/test-cards.md", command_doc)])?;
    let command = resource_named(&fixture, "test-cards")?;
    assert_eq!(command.kind, ResourceKind::Command);

    let scratch = fixture_in(home_with_every_reader()?)?;
    install_plugin_members(&scratch, &[("commands/test-cards.md", command_doc)])?;
    let scratch_command = resource_named(&scratch, "test-cards")?;
    deliver(&scratch, &scratch_command, HarnessId::ClaudeCode)?;
    let delivered_skill = fs::read(
        scratch
            .home
            .path()
            .join(".claude/skills/kitling/skills/release-tools-test-cards/SKILL.md"),
    )?;

    let plugin_copy = fixture
        .home
        .path()
        .join(".claude/skills/kitling/skills/release-tools-test-cards");
    fs::create_dir_all(&plugin_copy)?;
    fs::create_dir_all(
        fixture
            .home
            .path()
            .join(".claude/skills/kitling/.claude-plugin"),
    )?;
    let manifest = fs::read(
        scratch
            .home
            .path()
            .join(".claude/skills/kitling/.claude-plugin/plugin.json"),
    )?;
    fs::write(
        fixture
            .home
            .path()
            .join(".claude/skills/kitling/.claude-plugin/plugin.json"),
        manifest,
    )?;
    fs::write(plugin_copy.join("SKILL.md"), delivered_skill)?;

    let candidates = observe(&fixture)?;
    adopt(&fixture, candidates)?;

    let all = resources(&fixture)?;
    assert_eq!(
        all.iter()
            .map(|r| (r.slug.to_string(), r.kind))
            .collect::<Vec<_>>(),
        vec![("test-cards".to_owned(), ResourceKind::Command)],
        "upstream Command copy in Kitling's plugin folder must not spawn a Skill duplicate"
    );
    assert!(all[0].sources.is_empty());
    Ok(())
}

#[test]
fn a_receiptless_rendered_codex_agent_is_not_adopted_as_an_underscored_duplicate()
-> Result<(), Box<dyn Error>> {
    let fixture = fixture_in(home_with_every_reader()?)?;
    let agent_doc = "---\nname: security-auditor\ndescription: Audits changes for security issues.\n---\n\nAudit the diff carefully.\n";
    install_plugin_members(&fixture, &[("agents/security-auditor.md", agent_doc)])?;
    let agent = resource_named(&fixture, "security-auditor")?;
    assert_eq!(agent.kind, ResourceKind::Agent);

    let scratch = fixture_in(home_with_every_reader()?)?;
    install_plugin_members(&scratch, &[("agents/security-auditor.md", agent_doc)])?;
    let scratch_agent = resource_named(&scratch, "security-auditor")?;
    deliver(&scratch, &scratch_agent, HarnessId::Codex)?;
    let codex_toml = fs::read_to_string(
        scratch
            .home
            .path()
            .join(".codex/agents/release-tools-security-auditor.toml"),
    )?;
    assert!(
        codex_toml.contains("name = \"release_tools_security_auditor\""),
        "Codex renders snake_case name: {codex_toml}"
    );

    let target = fixture
        .home
        .path()
        .join(".codex/agents/release-tools-security-auditor.toml");
    fs::create_dir_all(target.parent().ok_or("no parent")?)?;
    fs::write(&target, &codex_toml)?;

    adopt(&fixture, observe(&fixture)?)?;
    let all = resources(&fixture)?;
    assert_eq!(
        all.iter()
            .map(|r| (r.name.clone(), r.slug.to_string(), r.kind))
            .collect::<Vec<_>>(),
        vec![(
            "security-auditor".to_owned(),
            "security-auditor".to_owned(),
            ResourceKind::Agent,
        )],
        "rendered Codex TOML must not spawn an underscored duplicate"
    );
    assert!(all[0].sources.is_empty());

    fs::write(
        &target,
        codex_toml.replace(
            "Audit the diff carefully.",
            "Audit the diff and check auth.",
        ),
    )?;
    adopt(&fixture, observe(&fixture)?)?;
    let all = resources(&fixture)?;
    assert_eq!(
        all.len(),
        1,
        "the edited copy takes no second, renamed Resource"
    );
    assert!(
        all[0].sources.iter().any(|source| source
            .logical_path
            .ends_with(".codex/agents/release-tools-security-auditor.toml")),
        "a user-edited Codex agent copy is kept as the person's own copy"
    );
    assert!(fs::read_to_string(&target)?.contains("check auth"));
    Ok(())
}

fn seed_plugin_command_echo(
    fixture: &Fixture,
    turn_command_off: bool,
) -> Result<(Resource, PathBuf, PathBuf), Box<dyn Error>> {
    let command_doc =
        "---\ndescription: Update CLAUDE.md with session learnings\n---\n\nUpdate CLAUDE.md.\n";
    install_plugin_members(fixture, &[("commands/revise-claude-md.md", command_doc)])?;
    let command = resource_named(fixture, "revise-claude-md")?;
    deliver(fixture, &command, HarnessId::ClaudeCode)?;
    let plugin_copy = fixture
        .home
        .path()
        .canonicalize()?
        .join(".claude/skills/kitling/skills/release-tools-revise-claude-md");
    let skill_bytes = fs::read(plugin_copy.join("SKILL.md"))?;

    let echo = ResourceAuthoring::default().adopt_native_resource(
        fixture.library.path(),
        storage::authoring::AdoptedResourceInput {
            invocation_policy: domain::resource::InvocationPolicy::default(),
            instruction: None,
            name: "revise-claude-md".into(),
            description: "Update CLAUDE.md with session learnings".into(),
            kind: ResourceKind::Skill,
            format: domain::resource::RepresentationFormat::AgentSkill,
            entrypoint_path: "SKILL.md".into(),
            files: vec![storage::authoring::AdoptedResourceFile {
                relative_path: "SKILL.md".into(),
                content: skill_bytes.clone(),
                executable: false,
                media_type: "text/markdown".into(),
            }],
            sources: vec![source_ref(
                "claude-plugin-echo",
                HarnessId::ClaudeCode,
                &plugin_copy.to_string_lossy(),
            )],
            linked_resource_id: None,
            delivered_command_harness: None,
            declared: domain::discovery::DeclaredMetadata::default(),
        },
    )?;
    assert_eq!(echo.kind, ResourceKind::Skill);
    deliver(fixture, &echo, HarnessId::Codex)?;
    let codex_copy = fixture
        .home
        .path()
        .canonicalize()?
        .join(".agents/skills/kitling-revise-claude-md");
    assert!(codex_copy.join("SKILL.md").is_file());

    if turn_command_off {
        let CommandResult::Mutation {
            outcome: MutationOutcome::TurnedOff { refused, .. },
            ..
        } = fixture.coordinator.mutate(LibraryMutation::TurnOff {
            resource_ids: vec![storage::test_support::test_id::<ResourceId>(
                command.id.clone(),
            )],
        })?
        else {
            return Err("expected turned off outcome".into());
        };
        assert!(refused.is_empty(), "{refused:?}");
        fs::create_dir_all(&plugin_copy)?;
        fs::write(plugin_copy.join("SKILL.md"), &skill_bytes)?;
    }
    Ok((command, plugin_copy, codex_copy))
}

#[test]
fn a_plugin_command_echo_leaves_when_the_command_is_off_and_clears_its_orphaned_copy()
-> Result<(), Box<dyn Error>> {
    let fixture = fixture_in(home_with_every_reader()?)?;
    let (command, plugin_copy, codex_copy) = seed_plugin_command_echo(&fixture, true)?;

    observe(&fixture)?;

    let remaining = resources(&fixture)?;
    assert_eq!(
        remaining
            .iter()
            .map(|r| (r.id.clone(), r.kind))
            .collect::<Vec<_>>(),
        vec![(command.id.clone(), ResourceKind::Command)]
    );
    assert!(
        !plugin_copy.exists(),
        "orphaned plugin copy should be removed while the Command is Off"
    );
    assert!(
        !codex_copy.exists(),
        "echo's own Codex delivery should be removed"
    );
    Ok(())
}

#[test]
fn a_plugin_command_echo_keeps_the_plugin_copy_while_the_command_is_on()
-> Result<(), Box<dyn Error>> {
    let fixture = fixture_in(home_with_every_reader()?)?;
    let (command, plugin_copy, codex_copy) = seed_plugin_command_echo(&fixture, false)?;
    let original_bytes = tree(&plugin_copy)?;

    observe(&fixture)?;

    let remaining = resources(&fixture)?;
    assert_eq!(
        remaining
            .iter()
            .map(|r| (r.id.clone(), r.kind))
            .collect::<Vec<_>>(),
        vec![(command.id.clone(), ResourceKind::Command)]
    );
    assert_eq!(
        tree(&plugin_copy)?,
        original_bytes,
        "the On Command's plugin copy must stay intact"
    );
    assert!(
        !codex_copy.exists(),
        "echo's own Codex delivery should be removed"
    );
    Ok(())
}

#[test]
fn an_edited_plugin_command_echo_is_not_deleted_automatically() -> Result<(), Box<dyn Error>> {
    let fixture = fixture_in(home_with_every_reader()?)?;
    let (_, plugin_copy, _) = seed_plugin_command_echo(&fixture, true)?;
    let edited = fs::read_to_string(plugin_copy.join("SKILL.md"))?
        .replace("Update CLAUDE.md.", "Update CLAUDE.md and AGENTS.md.");
    fs::write(plugin_copy.join("SKILL.md"), &edited)?;

    observe(&fixture)?;

    assert_eq!(
        resources(&fixture)?.len(),
        2,
        "an echo modified on disk must not be removed automatically"
    );
    assert_eq!(fs::read_to_string(plugin_copy.join("SKILL.md"))?, edited);
    Ok(())
}

const REVISE_COMMAND: &str =
    "---\ndescription: Update CLAUDE.md with session learnings\n---\n\nUpdate CLAUDE.md.\n";

/// What an earlier Kitling wrote into `~/.agents/skills/revise-claude-md` for the Command: its
/// rendering as a skill, marked explicitly invoked (Codex's policy file is written beside it).
fn rendered_command_skill() -> Result<Vec<u8>, Box<dyn Error>> {
    let scratch = fixture_in(home_with_every_reader()?)?;
    install_plugin_members(
        &scratch,
        &[("commands/revise-claude-md.md", REVISE_COMMAND)],
    )?;
    let command = resource_named(&scratch, "revise-claude-md")?;
    deliver(&scratch, &command, HarnessId::ClaudeCode)?;
    let skill = fs::read_to_string(
        scratch
            .home
            .path()
            .canonicalize()?
            .join(".claude/skills/kitling/skills/release-tools-revise-claude-md/SKILL.md"),
    )?;
    // An earlier Kitling named the Command's skill without its plugin's name.
    Ok(skill
        .replace(
            "name: release-tools-revise-claude-md\n",
            "name: revise-claude-md\n",
        )
        .replacen("---\n", "---\ndisable-model-invocation: true\n", 1)
        .into_bytes())
}

fn write_agents_skill(
    fixture: &Fixture,
    skill: &[u8],
    policy: Option<&str>,
) -> Result<PathBuf, Box<dyn Error>> {
    let folder = fixture
        .home
        .path()
        .canonicalize()?
        .join(".agents/skills/revise-claude-md");
    fs::create_dir_all(folder.join("agents"))?;
    fs::write(folder.join("SKILL.md"), skill)?;
    if let Some(policy) = policy {
        fs::write(folder.join("agents/openai.yaml"), policy)?;
    }
    Ok(folder)
}

const NO_IMPLICIT_INVOCATION: &str = "policy:\n  allow_implicit_invocation: false\n";

fn kinds(fixture: &Fixture) -> Result<Vec<(String, ResourceKind)>, Box<dyn Error>> {
    Ok(resources(fixture)?
        .into_iter()
        .map(|resource| (resource.slug.to_string(), resource.kind))
        .collect())
}

fn trashed_names(fixture: &Fixture) -> Vec<String> {
    let Ok(entries) = fs::read_dir(fixture.home.path().join(".Trash")) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect()
}

#[test]
fn an_echoed_command_skill_in_agents_skills_leaves_for_the_trash_and_the_command_delivers()
-> Result<(), Box<dyn Error>> {
    let fixture = fixture_in(home_with_every_reader()?)?;
    let skill = rendered_command_skill()?;
    install_plugin_members(
        &fixture,
        &[("commands/revise-claude-md.md", REVISE_COMMAND)],
    )?;
    let folder = write_agents_skill(&fixture, &skill, Some(NO_IMPLICIT_INVOCATION))?;
    adopt(&fixture, observe(&fixture)?)?;
    assert_eq!(
        kinds(&fixture)?.len(),
        2,
        "the echo was adopted as a Skill first"
    );

    observe(&fixture)?;

    assert_eq!(
        kinds(&fixture)?,
        [("revise-claude-md".to_owned(), ResourceKind::Command)]
    );
    assert!(!folder.exists(), "the echo's folder left");
    assert_eq!(trashed_names(&fixture), ["revise-claude-md"]);
    let command = resource_named(&fixture, "revise-claude-md")?;
    deliver(&fixture, &command, HarnessId::ClaudeCode)?;
    Ok(())
}

#[test]
fn an_echoed_command_skill_adopted_before_the_plugin_install_leaves_after_it()
-> Result<(), Box<dyn Error>> {
    let fixture = fixture_in(home_with_every_reader()?)?;
    let skill = rendered_command_skill()?;
    let folder = write_agents_skill(&fixture, &skill, Some(NO_IMPLICIT_INVOCATION))?;
    adopt(&fixture, observe(&fixture)?)?;
    assert_eq!(
        kinds(&fixture)?,
        [("revise-claude-md".to_owned(), ResourceKind::Skill)]
    );

    install_plugin_members(
        &fixture,
        &[("commands/revise-claude-md.md", REVISE_COMMAND)],
    )?;

    assert_eq!(
        kinds(&fixture)?,
        [("revise-claude-md".to_owned(), ResourceKind::Command)],
        "the install itself clears the echo"
    );
    assert!(!folder.exists());
    assert_eq!(trashed_names(&fixture), ["revise-claude-md"]);
    Ok(())
}

#[test]
fn a_user_skill_with_a_commands_body_but_no_invocation_markers_is_kept()
-> Result<(), Box<dyn Error>> {
    let fixture = fixture_in(home_with_every_reader()?)?;
    let skill = String::from_utf8(rendered_command_skill()?)?
        .replace("disable-model-invocation: true\n", "");
    // The same body, but the person's own skill: neither marker.
    assert!(!skill.contains("disable-model-invocation"), "{skill}");
    install_plugin_members(
        &fixture,
        &[("commands/revise-claude-md.md", REVISE_COMMAND)],
    )?;
    let folder = write_agents_skill(&fixture, skill.as_bytes(), None)?;
    adopt(&fixture, observe(&fixture)?)?;
    let before = tree(&folder)?;

    observe(&fixture)?;

    let kinds = kinds(&fixture)?;
    assert_eq!(kinds.len(), 2, "{kinds:?}");
    assert!(kinds.iter().any(|(_, kind)| *kind == ResourceKind::Command));
    assert!(kinds.iter().any(|(_, kind)| *kind == ResourceKind::Skill));
    assert_eq!(tree(&folder)?, before, "the person's skill is untouched");
    assert!(trashed_names(&fixture).is_empty());
    Ok(())
}
