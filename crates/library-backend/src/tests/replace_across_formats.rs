//! Replace across formats: a plugin's Claude Code command or agent may replace the Library's
//! command or agent of the same name that was adopted from another harness (a Codex prompt, a
//! Cursor or `OpenCode` command) or made in Kitling, since Replace takes the incoming files
//! whole and delivery renders them for every harness. When the Library's one already holds the
//! same content everywhere (its files, and each harness copy as it is or as Kitling renders it
//! there), adding the plugin takes it over without asking.

use super::upstream::{
    Fixture, committed, defaults, fixture, install_plugin, latest_origin, plan, plugin_kind,
    plugin_preview, resolve_as, resource, reviewed_update, snapshot,
};
use super::*;
use domain::identifiers::RevisionId;
use domain::resource::RepresentationFormat;
use domain::revision::RevisionOrigin;
use domain::upstream::{UpstreamSnapshot, UpstreamSourceKind};
use engine::install_preview::NotReplaceable;
use engine::one_click::{ClashOptions, InstallChoices, NameAnswer, install_questions};
use engine::operation::Actor;
use engine::upstream::{MemberChoice, ReviewedUpstream};
use std::error::Error;

const REFS: &str = "---\nname: refs\ndescription: |\n  Find all references.\n  Second line.\n\
                    disable-model-invocation: true\n---\nFind refs of $ARGUMENTS.\n";
const SEARCH: &str = "---\nname: search\ndescription: Search code.\n\
                      disable-model-invocation: true\n---\nSearch for $ARGUMENTS.\n";
const OLD_SEARCH: &str = "---\ndescription: My old search.\n---\nGrep for $ARGUMENTS.\n";
const PLUGIN_JSON: &str = r#"{"name": "grepika", "version": "1.0.0"}"#;

/// `refs` as Kitling delivers it to `OpenCode`: its own header, then the command as it is.
fn refs_rendered_for_opencode() -> String {
    format!(
        "---\ndescription: \"Find all references.\\nSecond line.\"\nautoinvoke: false\n---\n\n{REFS}"
    )
}

/// Writes `files` (home-relative path, content) and makes every harness folder present.
fn write_home(fixture: &Fixture, files: &[(&str, &str)]) -> Result<(), Box<dyn Error>> {
    let home = fixture.home.path();
    for root in [".claude", ".codex", ".cursor", ".config/opencode"] {
        fs::create_dir_all(home.join(root))?;
    }
    for (path, content) in files {
        let path = home.join(path);
        fs::create_dir_all(path.parent().ok_or("a folder")?)?;
        fs::write(path, content)?;
    }
    Ok(())
}

/// Observes the harness folders and adopts what they hold, as the desktop's refresh does.
fn adopt_harness_copies(fixture: &Fixture) -> Result<(), Box<dyn Error>> {
    let CommandResult::SourceRefresh { result, .. } =
        fixture
            .coordinator
            .execute(LibraryCommand::ObserveSources {
                generation: fixture.coordinator.current_generation()?,
                request: SourceRefreshRequest::full_scan(),
            })?
    else {
        return Err("source observation did not complete".into());
    };
    fixture.coordinator.execute(LibraryCommand::Mutate {
        generation: fixture.coordinator.current_generation()?,
        mutation: LibraryMutation::AdoptNativeResources {
            candidates: result
                .candidates
                .into_iter()
                .map(|candidate| candidate.candidate)
                .collect(),
        },
    })?;
    Ok(())
}

/// The Library's only Resource named `name`.
fn named(fixture: &Fixture, name: &str) -> Result<domain::resource::Resource, Box<dyn Error>> {
    let matching = load_test_snapshot(fixture.library.path())?
        .resources
        .into_iter()
        .filter(|resource| resource.name == name)
        .collect::<Vec<_>>();
    let [only] = matching.as_slice() else {
        return Err(format!("one {name}: {matching:?}").into());
    };
    Ok(only.clone())
}

fn id_of(resource: &domain::resource::Resource) -> Result<ResourceId, Box<dyn Error>> {
    Ok(ResourceId::try_new(resource.id.to_string())?)
}

/// The grepika plugin with `files` (plugin-relative path, content).
fn grepika(files: &[(&str, &str)], commit: char) -> Result<UpstreamSnapshot, Box<dyn Error>> {
    let mut all = vec![(".claude-plugin/plugin.json", PLUGIN_JSON, false)];
    all.extend(files.iter().map(|(path, content)| (*path, *content, false)));
    snapshot(commit, &all)
}

fn grepika_kind() -> Result<UpstreamSourceKind, Box<dyn Error>> {
    plugin_kind("plugins/grepika", None)
}

/// The one-click review of every member with `choices`.
fn review(
    fixture: &Fixture,
    kind: &UpstreamSourceKind,
    snapshot: &UpstreamSnapshot,
    choices: &InstallChoices,
) -> Result<ReviewedUpstream, Box<dyn Error>> {
    let preview = plugin_preview(fixture, kind, snapshot)?;
    Ok(ReviewedUpstream {
        kind: kind.clone(),
        base_pin: None,
        commit: snapshot.commit.clone(),
        upstream_digest: snapshot.upstream_digest.clone(),
        members: engine::one_click::one_click_members(&preview, choices)?,
        request_id: None,
        project_id: None,
        origin: engine::upstream::InstallOrigin::Reviewed,
    })
}

/// Plans every available Target of `resource_id` as automatic delivery does and applies each
/// plan it would apply.
fn deliver(fixture: &Fixture, resource_id: &ResourceId) -> Result<(), Box<dyn Error>> {
    let mut snapshot = load_test_snapshot(fixture.library.path())?;
    apply_harness_inventory(&mut snapshot, &fixture.environment);
    for target in snapshot.targets {
        let resource = resource(fixture, resource_id)?;
        if !target.available || !target.supports_kind(resource.kind) {
            continue;
        }
        let planned = fixture
            .coordinator
            .execute(LibraryCommand::PrepareInstallPlan {
                generation: fixture.coordinator.current_generation()?,
                resource_id: resource_id.clone(),
                target_id: target.id.to_string(),
                expected_target_root: target
                    .install_root(resource.kind)
                    .to_string_lossy()
                    .into_owned(),
                precondition: current_precondition(&fixture.coordinator, resource_id)?,
                targets: None,
            });
        let Ok(CommandResult::TargetInstallPlan { plan, .. }) = planned else {
            continue;
        };
        if !plan.needs_automatic_delivery(&resource) {
            continue;
        }
        fixture.coordinator.execute(LibraryCommand::Mutate {
            generation: fixture.coordinator.current_generation()?,
            mutation: LibraryMutation::Install {
                plan: Box::new(plan.into_plan()),
            },
        })?;
    }
    Ok(())
}

/// The names of the files in the home-relative folder `folder`, sorted.
fn listing(fixture: &Fixture, folder: &str) -> Result<Vec<String>, Box<dyn Error>> {
    let mut names = fs::read_dir(fixture.home.path().join(folder))?
        .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
        .collect::<Result<Vec<_>, std::io::Error>>()?;
    names.sort();
    Ok(names)
}

fn home_text(fixture: &Fixture, path: &str) -> Result<String, Box<dyn Error>> {
    Ok(fs::read_to_string(fixture.home.path().join(path))?)
}

/// The user's case: `search` was adopted from a Codex prompt and `refs` from a Cursor command
/// and an `OpenCode` command, holding exactly what grepika's Claude Code commands hold (the
/// `OpenCode` copy as Kitling renders it there). Adding grepika asks nothing about them: each
/// existing command follows grepika, nothing is duplicated, and each harness ends with one
/// copy of each command.
#[test]
fn identical_commands_adopted_from_other_harnesses_are_taken_over_without_asking()
-> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let opencode_refs = refs_rendered_for_opencode();
    write_home(
        &fixture,
        &[
            (".codex/prompts/search.md", SEARCH),
            (".cursor/commands/refs.md", REFS),
            (".config/opencode/commands/refs.md", &opencode_refs),
        ],
    )?;
    adopt_harness_copies(&fixture)?;
    let refs = named(&fixture, "refs")?;
    let search = named(&fixture, "search")?;
    assert_eq!(search.format, RepresentationFormat::CodexPromptMarkdown);
    assert_eq!(refs.sources.len(), 2, "both copies joined refs");

    let kind = grepika_kind()?;
    let snapshot = grepika(
        &[("commands/refs.md", REFS), ("commands/search.md", SEARCH)],
        'a',
    )?;
    let questions = install_questions(&plugin_preview(&fixture, &kind, &snapshot)?);
    assert_eq!(
        questions
            .clashes
            .iter()
            .map(|clash| (clash.name.as_str(), clash.options))
            .collect::<Vec<_>>(),
        [
            ("refs", ClashOptions::TakesOver),
            ("search", ClashOptions::TakesOver)
        ]
    );
    assert_eq!(questions.name_questions().count(), 0, "nothing is asked");

    let reviewed = review(&fixture, &kind, &snapshot, &InstallChoices::default())?;
    assert_eq!(
        reviewed
            .members
            .iter()
            .map(|member| member.choice.clone())
            .collect::<Vec<_>>(),
        [
            MemberChoice::Replace(id_of(&refs)?),
            MemberChoice::Replace(id_of(&search)?)
        ]
    );
    let (source_id, changed) = committed(install_plugin(&fixture, &kind, &snapshot, reviewed)?)?;
    assert_eq!(changed.len(), 2, "both are delivered again: {changed:?}");
    for (name, original) in [("refs", &refs), ("search", &search)] {
        let after = named(&fixture, name)?;
        assert_eq!(after.id, original.id, "{name} keeps its identity");
        assert_eq!(after.format, RepresentationFormat::ClaudeCommandMarkdown);
        assert!(
            after.sources.is_empty(),
            "{name}'s copies left: {:?}",
            after.sources
        );
        assert!(
            LibraryStore::open(fixture.library.path())?
                .upstream_source(source_id.as_str())?
                .ok_or("stored")?
                .member(after.id.as_str())
                .is_some(),
            "{name} follows grepika"
        );
        deliver(&fixture, &id_of(&after)?)?;
    }
    assert_eq!(
        listing(&fixture, ".codex/prompts")?,
        ["refs.md", "search.md"]
    );
    assert_eq!(home_text(&fixture, ".codex/prompts/search.md")?, SEARCH);
    assert_eq!(
        listing(&fixture, ".cursor/commands")?,
        ["refs.md", "search.md"]
    );
    assert_eq!(
        listing(&fixture, ".config/opencode/commands")?,
        ["refs.md", "search.md"]
    );
    assert_eq!(
        home_text(&fixture, ".config/opencode/commands/refs.md")?,
        opencode_refs
    );
    Ok(())
}

/// A command adopted as a Codex prompt (and joined by Cursor and `OpenCode` copies) with other
/// content than the plugin's Claude Code command: Replace is offered and makes it one Resource
/// with the incoming format and files as its newest version, the old one in its history. Every
/// harness then gets the new command once, in place of the old copy; the next update applies
/// against the new files, and going back to the old version works.
#[test]
fn replace_takes_a_command_of_another_format_and_delivers_it_everywhere()
-> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    write_home(
        &fixture,
        &[
            (".codex/prompts/search.md", OLD_SEARCH),
            (".cursor/commands/search.md", OLD_SEARCH),
            (".config/opencode/commands/search.md", OLD_SEARCH),
        ],
    )?;
    adopt_harness_copies(&fixture)?;
    let before = named(&fixture, "search")?;
    assert_ne!(before.format, RepresentationFormat::ClaudeCommandMarkdown);
    let search = id_of(&before)?;

    let kind = grepika_kind()?;
    let snapshot = grepika(&[("commands/search.md", SEARCH)], 'a')?;
    let questions = install_questions(&plugin_preview(&fixture, &kind, &snapshot)?);
    let [clash] = questions.clashes.as_slice() else {
        return Err(format!("one clash: {:?}", questions.clashes).into());
    };
    assert_eq!(
        clash.options,
        ClashOptions::KeepOrReplace,
        "Replace is offered"
    );
    let choices = InstallChoices {
        names: [(clash.upstream_path.clone(), NameAnswer::Replace)].into(),
        ..InstallChoices::default()
    };
    let reviewed = review(&fixture, &kind, &snapshot, &choices)?;
    let CommandResult::Mutation {
        outcome:
            MutationOutcome::UpstreamCommitted {
                source_id,
                replaced,
                ..
            },
        ..
    } = install_plugin(&fixture, &kind, &snapshot, reviewed)?
    else {
        return Err("the install did not commit".into());
    };
    let after = named(&fixture, "search")?;
    assert_eq!(after.id, before.id);
    assert_eq!(after.format, RepresentationFormat::ClaudeCommandMarkdown);
    assert_eq!(after.entrypoint_content, SEARCH);
    assert_eq!(after.sources, [] as [domain::resource::NativeSourceRef; 0]);
    assert!(matches!(
        latest_origin(&fixture, &search)?,
        Some(RevisionOrigin::ReceivedFromUpstream { .. })
    ));
    assert!(
        LibraryStore::open(fixture.library.path())?
            .recoverable_bundle_digests(&search)?
            .contains(&before.bundle_digest.to_string()),
        "the old version stays in its history"
    );

    deliver(&fixture, &search)?;
    for folder in [
        ".codex/prompts",
        ".cursor/commands",
        ".config/opencode/commands",
    ] {
        assert_eq!(listing(&fixture, folder)?, ["search.md"], "{folder}");
        let text = home_text(&fixture, &format!("{folder}/search.md"))?;
        assert!(text.contains("Search for $ARGUMENTS."), "{folder}: {text}");
        assert!(!text.contains("Grep for"), "{folder} is not stale: {text}");
    }
    assert!(
        home_text(&fixture, ".claude/skills/kitling/skills/search/SKILL.md")?
            .contains("Search for $ARGUMENTS."),
        "Claude Code gets it in Kitling's plugin"
    );

    // The next update applies against the new files.
    let newer = SEARCH.replace("Search for", "Search everywhere for");
    let update = grepika(&[("commands/search.md", &newer)], 'b')?;
    let planned = plan(&fixture, &source_id, &update)?;
    committed(resolve_as(
        &fixture,
        &source_id,
        &update,
        defaults(&planned),
        update_review(&kind, &update, &planned)?,
        Actor::app(),
    )?)?;
    assert_eq!(resource(&fixture, &search)?.entrypoint_content, newer);

    // Going back to the version before Replace works and keeps the new format.
    let [replaced] = replaced.as_ref() else {
        return Err(format!("one replaced: {replaced:?}").into());
    };
    restore(&fixture, &search, &replaced.previous_revision_id)?;
    let restored = resource(&fixture, &search)?;
    assert_eq!(restored.entrypoint_content, OLD_SEARCH);
    assert_eq!(restored.format, RepresentationFormat::ClaudeCommandMarkdown);
    deliver(&fixture, &search)?;
    assert_eq!(listing(&fixture, ".codex/prompts")?, ["search.md"]);
    assert!(home_text(&fixture, ".codex/prompts/search.md")?.contains("Grep for"));
    Ok(())
}

/// The review of an update of the grepika source to `update` taking every default.
fn update_review(
    kind: &UpstreamSourceKind,
    update: &UpstreamSnapshot,
    planned: &engine::upstream::UpstreamUpdatePlan,
) -> Result<ReviewedUpstream, Box<dyn Error>> {
    let mut reviewed = reviewed_update(update, planned, &[])?;
    reviewed.kind = kind.clone();
    Ok(reviewed)
}

/// Restores `revision_id` of `resource_id` over its current head.
fn restore(
    fixture: &Fixture,
    resource_id: &ResourceId,
    revision_id: &RevisionId,
) -> Result<(), Box<dyn Error>> {
    let head = LibraryStore::open(fixture.library.path())?
        .resource_head(resource_id)?
        .ok_or("a head")?
        .revision_id;
    fixture.coordinator.execute(LibraryCommand::Mutate {
        generation: fixture.coordinator.current_generation()?,
        mutation: LibraryMutation::RestoreRevision {
            resource_id: resource_id.clone(),
            revision_id: revision_id.clone(),
            expected_head_revision_id: head,
        },
    })?;
    Ok(())
}

/// A Kitling-made agent keeps its files at `AGENT.md`; a plugin's sits at `reviewer.md`.
/// Replace may still make it the plugin's agent, whose entrypoint it then takes, and the
/// next update reaches that entrypoint.
#[test]
fn replace_takes_an_agent_whose_entrypoint_sits_elsewhere() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let agent = ResourceAuthoring::default().create_resource(
        fixture.library.path(),
        domain::inputs::CreateResourceInput {
            kind: ResourceKind::Agent,
            ..storage::test_support::skill_input("reviewer", "Review.\n")
        },
    )?;
    assert_ne!(agent.entrypoint_path, "reviewer.md");
    let agent_id = ResourceId::try_new(agent.id.to_string())?;
    let theirs = "---\nname: reviewer\ndescription: Reviews changes.\n---\nReview theirs.\n";
    let kind = grepika_kind()?;
    let snapshot = grepika(&[("agents/reviewer.md", theirs)], 'a')?;
    let questions = install_questions(&plugin_preview(&fixture, &kind, &snapshot)?);
    let [clash] = questions.clashes.as_slice() else {
        return Err(format!("one clash: {:?}", questions.clashes).into());
    };
    assert_eq!(clash.options, ClashOptions::KeepOrReplace);
    let choices = InstallChoices {
        names: [(clash.upstream_path.clone(), NameAnswer::Replace)].into(),
        ..InstallChoices::default()
    };
    let reviewed = review(&fixture, &kind, &snapshot, &choices)?;
    let (source_id, _) = committed(install_plugin(&fixture, &kind, &snapshot, reviewed)?)?;
    let after = resource(&fixture, &agent_id)?;
    assert_eq!(after.entrypoint_path, "reviewer.md");
    assert_eq!(after.entrypoint_content, theirs);

    let newer = theirs.replace("Review theirs.", "Review theirs twice.");
    let update = grepika(&[("agents/reviewer.md", &newer)], 'b')?;
    let planned = plan(&fixture, &source_id, &update)?;
    committed(resolve_as(
        &fixture,
        &source_id,
        &update,
        defaults(&planned),
        update_review(&kind, &update, &planned)?,
        Actor::app(),
    )?)?;
    assert_eq!(resource(&fixture, &agent_id)?.entrypoint_content, newer);
    Ok(())
}

/// An agent whose `OpenCode` copy was edited there cannot be replaced (that copy would be
/// lost), and the preview says why, naming the harness.
#[test]
fn an_agent_edited_in_a_harness_keeps_yours_and_says_where() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let reviewer = "---\nname: reviewer\ndescription: Reviews changes.\n---\nReview.\n";
    write_home(
        &fixture,
        &[
            (".claude/agents/reviewer.md", reviewer),
            (".config/opencode/agents/reviewer.md", reviewer),
        ],
    )?;
    adopt_harness_copies(&fixture)?;
    fs::write(
        fixture
            .home
            .path()
            .join(".config/opencode/agents/reviewer.md"),
        format!("{reviewer}Also check the tests.\n"),
    )?;
    let kind = grepika_kind()?;
    let theirs = reviewer.replace("Review.", "Review theirs.");
    let snapshot = grepika(&[("agents/reviewer.md", &theirs)], 'a')?;
    let preview = plugin_preview(&fixture, &kind, &snapshot)?;
    let incoming = preview.members[0]
        .preview
        .as_ref()
        .map_err(ToString::to_string)?;
    assert_eq!(
        incoming.replaceable,
        Some(Err(NotReplaceable::EditedIn(HarnessId::OpenCode)))
    );
    let questions = install_questions(&preview);
    assert_eq!(
        questions
            .clashes
            .iter()
            .map(|clash| clash.options)
            .collect::<Vec<_>>(),
        [ClashOptions::KeepYoursOnly(NotReplaceable::EditedIn(
            HarnessId::OpenCode
        ))]
    );
    Ok(())
}

/// A Codex agent (TOML) replaced by a plugin's Claude Code agent (Markdown): Replace works and
/// Codex gets the new agent in place of the old file, while going back to the TOML version is
/// refused with a reason, since the agent is now Markdown and that version would not read as
/// one. The agent stays as it is.
#[test]
fn going_back_to_a_version_in_another_format_is_refused() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    write_home(
        &fixture,
        &[(
            ".codex/agents/reviewer.toml",
            "name = \"reviewer\"\ndescription = \"Reviews changes.\"\n\
             developer_instructions = \"Review.\"\n",
        )],
    )?;
    adopt_harness_copies(&fixture)?;
    let before = named(&fixture, "reviewer")?;
    assert_eq!(before.format, RepresentationFormat::CodexAgentToml);
    let agent = id_of(&before)?;
    let theirs = "---\nname: reviewer\ndescription: Reviews changes.\n---\nReview theirs.\n";
    let kind = grepika_kind()?;
    let snapshot = grepika(&[("agents/reviewer.md", theirs)], 'a')?;
    let questions = install_questions(&plugin_preview(&fixture, &kind, &snapshot)?);
    let [clash] = questions.clashes.as_slice() else {
        return Err(format!("one clash: {:?}", questions.clashes).into());
    };
    let choices = InstallChoices {
        names: [(clash.upstream_path.clone(), NameAnswer::Replace)].into(),
        ..InstallChoices::default()
    };
    let reviewed = review(&fixture, &kind, &snapshot, &choices)?;
    let CommandResult::Mutation {
        outcome: MutationOutcome::UpstreamCommitted { replaced, .. },
        ..
    } = install_plugin(&fixture, &kind, &snapshot, reviewed)?
    else {
        return Err("the install did not commit".into());
    };
    let after = resource(&fixture, &agent)?;
    assert_eq!(after.format, RepresentationFormat::ClaudeAgentMarkdown);
    assert_eq!(after.entrypoint_path, "reviewer.md");
    deliver(&fixture, &agent)?;
    assert_eq!(listing(&fixture, ".codex/agents")?, ["reviewer.toml"]);
    assert!(home_text(&fixture, ".codex/agents/reviewer.toml")?.contains("Review theirs."));

    let [replaced] = replaced.as_ref() else {
        return Err(format!("one replaced: {replaced:?}").into());
    };
    let refused = restore(&fixture, &agent, &replaced.previous_revision_id);
    let message = refused.err().ok_or("going back is refused")?.to_string();
    assert!(
        message.contains("another format"),
        "the refusal says why: {message}"
    );
    assert_eq!(resource(&fixture, &agent)?.entrypoint_content, theirs);
    Ok(())
}
