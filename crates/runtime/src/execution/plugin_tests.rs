//! Harness plugins end to end (sources plan, Phase 8): fixture plugin records under an isolated
//! harness home decide which Targets automatic delivery skips.

use super::*;
use crate::test_support::TestResult;
use domain::harness::HarnessId;

const SKILL: &str = "---\nname: release-notes\ndescription: Write release notes\n---\n\n# Notes\n";
const EDITED_SKILL: &str = "---\nname: release-notes\ndescription: Write release notes\nallowed-tools: Bash\n---\n\n# My edit\n";

struct PluginFixture {
    root: tempfile::TempDir,
    home: std::path::PathBuf,
    harness: CreateHarness,
}

impl PluginFixture {
    fn new() -> TestResult<Self> {
        Self::with_configuration(&linked_configuration())
    }

    fn with_configuration(configuration: &HarnessConfiguration) -> TestResult<Self> {
        let root = tempfile::tempdir()?;
        let home = root.path().canonicalize()?.join("home");
        let library = root.path().join("library");
        std::fs::create_dir_all(home.join(".claude"))?;
        std::fs::create_dir_all(home.join(".codex"))?;
        std::fs::create_dir_all(&library)?;
        let harness = CreateHarness::new(&home, &library, configuration);
        Ok(Self {
            root,
            home,
            harness,
        })
    }

    fn reopen_unobserved(&mut self, configuration: &HarnessConfiguration) {
        self.harness.runtime.close();
        let location =
            storage::library_location::resolve_library_location(&self.root.path().join("library"))
                .unwrap_or_else(|error| panic!("library location: {error}"));
        self.harness = CreateHarness {
            runtime: LibraryRuntime::open(
                location,
                configuration.clone(),
                HarnessEnvironment::for_home(&self.home),
            )
            .unwrap_or_else(|error| panic!("library runtime: {error}")),
        };
    }

    fn trust_project(&self, name: &str) -> TestResult {
        let project = storage::library_store::LibraryStore::open(self.root.path().join("library"))?
            .authoritative_snapshot()?
            .projects
            .into_iter()
            .find(|project| project.name == name)
            .ok_or("no Project")?;
        let CommandResult::ProjectTrust { summary } = self
            .harness
            .runtime
            .execute(LibraryCommand::ReadProjectTrust {
                generation: self.harness.coordinator().current_generation()?,
                project_id: project.id.clone(),
            })
            .map_err(|failure| failure.detail)?
        else {
            return Err("trust read returned another result".into());
        };
        mutate(
            &self.harness,
            engine::mutations::LibraryMutation::TrustProject {
                project_id: project.id,
                resources: summary.resources,
                scripts: summary.scripts,
            },
        )?;
        Ok(())
    }

    fn write(path: &Path, text: &str) -> TestResult {
        std::fs::create_dir_all(path.parent().ok_or("no parent")?)?;
        std::fs::write(path, text)?;
        Ok(())
    }

    fn install_plugin(&self, text: &str) -> TestResult {
        let folder = self
            .home
            .join(".claude/plugins/cache/acme/acme-tools/1.0.0");
        Self::write(&folder.join("skills/release-notes/SKILL.md"), text)?;
        Self::write(
            &self.home.join(".claude/plugins/installed_plugins.json"),
            &format!(
                "{{\"version\": 2, \"plugins\": {{\"acme-tools@acme\": [{{\"scope\": \"user\", \
                 \"installPath\": {:?}}}]}}}}",
                folder.display().to_string()
            ),
        )
    }

    fn enable_plugin(&self, enabled: bool) -> TestResult {
        Self::write(
            &self.home.join(".claude/settings.json"),
            &format!("{{\"enabledPlugins\": {{\"acme-tools@acme\": {enabled}}}}}"),
        )
    }

    fn observe(&self) {
        assert!(
            self.harness
                .scheduler()
                .enqueue_reconcile_sources(SourceRefreshRequest::full_scan())
        );
        self.harness.runtime.run_until_idle();
    }

    fn import(&self, text: &str) -> TestResult<domain::identifiers::ResourceId> {
        let folder = self.root.path().join("import/release-notes");
        Self::write(&folder.join("SKILL.md"), text)?;
        let reviewed = engine::install_preview::ReviewedInstall {
            bundle_digest: Some(harnesses::folder_import::read_folder(&folder)?.digest),
            allowed: Vec::new(),
            declined: Vec::new(),
            excluded_target_ids: Vec::new(),
            request_id: None,
            project_id: None,
        };
        match mutate(
            &self.harness,
            engine::mutations::LibraryMutation::ImportFolder {
                path: folder.display().to_string(),
                project_id: None,
                reviewed: Box::new(reviewed),
            },
        )? {
            engine::mutations::MutationOutcome::Resource { resource_id }
            | engine::mutations::MutationOutcome::ResourceCommitted { resource_id, .. } => {
                Ok(resource_id)
            }
            outcome => Err(format!("import returned {outcome:?}").into()),
        }
    }

    fn detail(
        &self,
        resource_id: &domain::identifiers::ResourceId,
    ) -> TestResult<engine::read_models::ResourceDetail> {
        self.read(LibraryCommand::ReadResourceReview {
            generation: self.harness.coordinator().current_generation()?,
            resource_id: resource_id.clone(),
        })
    }

    fn plain_detail(
        &self,
        resource_id: &domain::identifiers::ResourceId,
    ) -> TestResult<engine::read_models::ResourceDetail> {
        self.read(LibraryCommand::ReadResource {
            generation: self.harness.coordinator().current_generation()?,
            resource_id: resource_id.clone(),
        })
    }

    fn read(&self, command: LibraryCommand) -> TestResult<engine::read_models::ResourceDetail> {
        match self.harness.runtime.execute(command) {
            Ok(CommandResult::Resource { detail, .. }) => Ok(*detail),
            Ok(_) => Err("read returned another result".into()),
            Err(failure) => Err(failure.detail.into()),
        }
    }

    fn claude_copy(&self) -> std::path::PathBuf {
        self.home
            .join(".claude/skills/kitling/skills/release-notes")
    }

    fn has_claude_copy(&self) -> bool {
        std::fs::symlink_metadata(self.claude_copy()).is_ok()
    }

    fn has_codex_copy(&self) -> bool {
        self.home
            .join(".agents/skills/release-notes/SKILL.md")
            .exists()
    }

    fn claude_receipt(
        detail: &engine::read_models::ResourceDetail,
    ) -> Option<&domain::installation::InstallationReceipt> {
        detail
            .installation_receipts
            .iter()
            .find(|receipt| receipt.harness == HarnessId::ClaudeCode)
    }

    fn add_project(&self, name: &str) -> TestResult {
        let project = self.root.path().join(name);
        std::fs::create_dir_all(&project)?;
        mutate(
            &self.harness,
            engine::mutations::LibraryMutation::AddProject {
                input: domain::inputs::AddProjectInput {
                    name: name.into(),
                    path: project.display().to_string(),
                },
            },
        )?;
        Ok(())
    }
}

fn claude_user_target(detail: &engine::read_models::ResourceDetail) -> Option<String> {
    detail
        .targets
        .iter()
        .find(|target| {
            target.harness == HarnessId::ClaudeCode && target.scope == domain::resource::Scope::User
        })
        .map(|target| target.id.to_string())
}

#[test]
fn an_enabled_plugin_skips_the_matching_target() -> TestResult {
    let fixture = PluginFixture::new()?;
    fixture.install_plugin(SKILL)?;
    fixture.enable_plugin(true)?;
    fixture.observe();

    let resource_id = fixture.import(SKILL)?;
    assert!(fixture.has_codex_copy(), "other harnesses still get it");
    assert!(
        !fixture.has_claude_copy(),
        "Claude Code loads it from the plugin"
    );
    let detail = fixture.detail(&resource_id)?;
    let provided = detail
        .plugin_provided
        .iter()
        .map(|provided| (provided.target_id.clone(), provided.plugin.as_str()))
        .collect::<Vec<_>>();
    assert_eq!(
        provided,
        [(
            claude_user_target(&detail).ok_or("no target")?,
            "acme-tools"
        )]
    );
    assert!(PluginFixture::claude_receipt(&detail).is_none());
    Ok(())
}

/// Deleting a Resource or turning it off leaves the plugin's own copy loading in its harness:
/// the deletion plan and the Turn off outcome both name that harness and plugin, so the user is
/// told it still loads there.
#[test]
fn delete_and_turn_off_say_which_plugin_still_loads_the_resource() -> TestResult {
    let fixture = PluginFixture::new()?;
    fixture.install_plugin(SKILL)?;
    fixture.enable_plugin(true)?;
    fixture.observe();
    let resource_id = fixture.import(SKILL)?;
    let acme_in_claude = vec![engine::read_models::PluginLoad {
        harness: HarnessId::ClaudeCode,
        plugin: "acme-tools".to_owned(),
        plugin_id: Some("acme-tools@acme".to_owned()),
        switch: None,
        from: None,
        unconfirmed: false,
    }];

    let plan = deletion_plan(&fixture, &fixture.detail(&resource_id)?)?;
    assert_eq!(plan.plugin_loads, acme_in_claude);

    let engine::mutations::MutationOutcome::TurnedOff { turned_off, .. } = mutate(
        &fixture.harness,
        engine::mutations::LibraryMutation::TurnOff {
            resource_ids: vec![resource_id],
        },
    )?
    else {
        return Err("Turn off returned another outcome".into());
    };
    let loads = turned_off
        .iter()
        .map(|resource| resource.plugin_loads.clone())
        .collect::<Vec<_>>();
    assert_eq!(loads, [acme_in_claude]);
    Ok(())
}

/// Codex can turn the one skill off: a delete or Turn off says so through the load's switch,
/// and once Codex's settings turn it off, a load is no longer a load and Turn on lists it to
/// turn on again.
#[test]
fn codex_plugin_skills_carry_the_switch_codex_turns_them_off_by() -> TestResult {
    let fixture = PluginFixture::new()?;
    PluginFixture::write(
        &fixture
            .home
            .join(".codex/plugins/cache/acme/acme-tools/1.0.0/skills/release-notes/SKILL.md"),
        SKILL,
    )?;
    let config = fixture.home.join(".codex/config.toml");
    let enabled = "[plugins.\"acme-tools@acme\"]\nenabled = true\n";
    PluginFixture::write(&config, enabled)?;
    fixture.observe();
    let resource_id = fixture.import(SKILL)?;
    let in_codex = |off| engine::read_models::PluginLoad {
        harness: HarnessId::Codex,
        plugin: "acme-tools".to_owned(),
        plugin_id: Some("acme-tools@acme".to_owned()),
        switch: Some(engine::read_models::SkillSwitch {
            name: "acme-tools:release-notes".to_owned(),
            off,
        }),
        from: None,
        unconfirmed: false,
    };
    assert_eq!(
        deletion_plan(&fixture, &fixture.detail(&resource_id)?)?.plugin_loads,
        [in_codex(false)]
    );

    let engine::mutations::MutationOutcome::TurnedOff { turned_off, .. } = mutate(
        &fixture.harness,
        engine::mutations::LibraryMutation::TurnOff {
            resource_ids: vec![resource_id.clone()],
        },
    )?
    else {
        return Err("Turn off returned another outcome".into());
    };
    assert_eq!(turned_off[0].plugin_loads, [in_codex(false)]);

    // What Codex's app server writes for that skill.
    PluginFixture::write(
        &config,
        &format!(
            "{enabled}[[skills.config]]\nname = \"acme-tools:release-notes\"\nenabled = false\n"
        ),
    )?;
    fixture.observe();
    let engine::mutations::MutationOutcome::TurnedOn {
        plugin_skills_off, ..
    } = mutate(
        &fixture.harness,
        engine::mutations::LibraryMutation::TurnOn {
            resource_ids: vec![resource_id],
        },
    )?
    else {
        return Err("Turn on returned another outcome".into());
    };
    assert_eq!(plugin_skills_off, [in_codex(true)]);
    Ok(())
}

/// Cursor loads Claude Code's plugins. Once a Claude Code plugin gives Cursor the same Skill,
/// a refresh removes the copy Kitling had delivered into `~/.cursor/skills`, unless it was
/// edited there; when the plugin stops giving it, Kitling's copy comes back.
#[test]
fn cursor_gets_a_skill_from_claude_codes_plugin_instead_of_kitlings_copy() -> TestResult {
    let fixture = PluginFixture::with_configuration(&HarnessConfiguration::new(
        true,
        [HarnessId::ClaudeCode, HarnessId::Cursor],
    ))?;
    std::fs::create_dir_all(fixture.home.join(".cursor"))?;
    crate::test_support::install_test_harness_stub(&fixture.home, ".cursor")?;
    let cursor_copy = fixture.home.join(".cursor/skills/release-notes/SKILL.md");
    let refresh = || {
        assert!(fixture.harness.scheduler().enqueue_refresh());
        fixture.harness.runtime.run_until_idle();
    };
    fixture.install_plugin(SKILL)?;
    fixture.enable_plugin(false)?;
    fixture.observe();
    let resource_id = fixture.import(SKILL)?;
    assert!(cursor_copy.exists(), "no plugin gives Cursor the Skill yet");

    fixture.enable_plugin(true)?;
    fixture.observe();
    let detail = fixture.detail(&resource_id)?;
    let cursor = detail
        .targets
        .iter()
        .find(|target| target.harness == HarnessId::Cursor)
        .ok_or("no Cursor target")?;
    assert_eq!(
        detail
            .plugin_providing(cursor.id.as_str())
            .and_then(|provided| provided.from),
        Some(HarnessId::ClaudeCode),
        "Cursor loads it from Claude Code's plugin"
    );
    refresh();
    assert!(!cursor_copy.exists(), "Kitling's duplicate goes");

    fixture.enable_plugin(false)?;
    fixture.observe();
    assert!(cursor_copy.exists(), "Kitling's copy comes back");

    // A copy changed in Cursor is someone's edit: it stays beside the plugin's.
    std::fs::write(&cursor_copy, SKILL.replace("# Notes", "# My notes"))?;
    fixture.enable_plugin(true)?;
    fixture.observe();
    refresh();
    assert!(cursor_copy.exists(), "an edited copy stays");
    Ok(())
}

#[test]
fn amp_loads_claude_codes_plugin_even_off_until_a_placeholder_hides_it() -> TestResult {
    let fixture = PluginFixture::with_configuration(&HarnessConfiguration::new(
        true,
        [HarnessId::ClaudeCode, HarnessId::Amp],
    ))?;
    std::fs::create_dir_all(fixture.home.join(".config/amp"))?;
    crate::test_support::install_test_harness_stub(&fixture.home, ".config/amp")?;
    fixture.install_plugin(SKILL)?;
    fixture.enable_plugin(false)?;
    fixture.observe();
    let resource_id = fixture.import(SKILL)?;
    let amp_provided = || -> TestResult<Option<engine::read_models::PluginProvidedTarget>> {
        let detail = fixture.detail(&resource_id)?;
        let amp = detail
            .targets
            .iter()
            .find(|target| target.harness == HarnessId::Amp)
            .ok_or("no Amp target")?;
        Ok(detail.plugin_providing(amp.id.as_str()).cloned())
    };
    let provided = amp_provided()?.ok_or("Amp loads the plugin Claude Code has off")?;
    assert_eq!(provided.from, Some(HarnessId::ClaudeCode));
    assert!(provided.switch.is_some_and(|switch| !switch.off));

    let environment = harnesses::inventory::HarnessEnvironment::for_home(&fixture.home);
    harnesses::skill_placeholders::write(&environment, HarnessId::Amp, "release-notes")?;
    fixture.observe();
    assert!(
        amp_provided()?
            .and_then(|provided| provided.switch)
            .is_some_and(|switch| switch.off),
        "the placeholder turns it off in Amp"
    );

    // Claude Code's cache no longer holds the plugin: the placeholder hides nothing and goes.
    std::fs::remove_dir_all(fixture.home.join(".claude/plugins/cache/acme"))?;
    fixture.observe();
    assert!(fixture.harness.scheduler().enqueue_refresh());
    fixture.harness.runtime.run_until_idle();
    assert!(
        !fixture
            .home
            .join(".config/amp/skills/release-notes")
            .exists()
    );
    Ok(())
}

#[test]
fn a_cursor_marketplace_plugin_is_said_to_maybe_load_a_skill_of_the_name_and_cursor_keeps_its_copy()
-> TestResult {
    let fixture =
        PluginFixture::with_configuration(&HarnessConfiguration::new(true, [HarnessId::Cursor]))?;
    crate::test_support::install_test_harness_stub(&fixture.home, ".cursor")?;
    let version = fixture
        .home
        .join(".cursor/plugins/cache/cursor-public/pstack/397c8660");
    PluginFixture::write(
        &version.join("skills/release-notes/SKILL.md"),
        &SKILL.replace("# Notes", "# pstack's notes"),
    )?;
    PluginFixture::write(&version.join(".cache-complete"), "")?;
    fixture.observe();
    let resource_id = fixture.import(SKILL)?;
    assert!(
        fixture
            .home
            .join(".cursor/skills/release-notes/SKILL.md")
            .exists(),
        "Kitling can't tell the plugin is on, so Cursor keeps Kitling's copy"
    );
    let detail = fixture.detail(&resource_id)?;
    assert!(detail.plugin_provided.is_empty());
    assert_eq!(
        detail
            .plugin_may_load
            .iter()
            .map(|load| (load.harness, load.plugin.as_str(), load.unconfirmed))
            .collect::<Vec<_>>(),
        [(HarnessId::Cursor, "pstack", true)],
        "matched by name, whatever its content"
    );
    Ok(())
}

#[test]
fn a_skill_no_enabled_plugin_provides_is_delivered() -> TestResult {
    for (case, enabled, skill) in [
        ("the plugin is off", false, SKILL.to_owned()),
        (
            "the user's own release-notes is not the plugin's",
            true,
            SKILL.replace("# Notes", "# My notes"),
        ),
    ] {
        let fixture = PluginFixture::new()?;
        fixture.install_plugin(SKILL)?;
        fixture.enable_plugin(enabled)?;
        fixture.observe();

        let resource_id = fixture.import(&skill)?;
        assert!(fixture.has_claude_copy(), "{case}");
        assert!(
            fixture.detail(&resource_id)?.plugin_provided.is_empty(),
            "{case}"
        );
    }
    Ok(())
}

#[test]
fn a_mutations_reconciliation_reads_no_plugin_record_and_the_next_observation_restores_delivery()
-> TestResult {
    let fixture = PluginFixture::new()?;
    fixture.install_plugin(SKILL)?;
    fixture.enable_plugin(true)?;
    fixture.observe();
    fixture.import(SKILL)?;
    assert!(!fixture.has_claude_copy());

    // The records now say disabled, but nothing has observed them: a mutation whose
    // reconciliation covers every Resource still decides from the cached observation.
    fixture.enable_plugin(false)?;
    fixture.add_project("first")?;
    assert!(
        !fixture.has_claude_copy(),
        "reconciliation read a plugin record instead of the cache"
    );

    // The next native observation sees the plugin disabled and reconciles every Resource.
    fixture.observe();
    assert!(
        fixture.has_claude_copy(),
        "a disabled plugin restores delivery"
    );
    Ok(())
}

#[test]
fn a_removed_plugin_restores_delivery_on_the_next_reconciliation() -> TestResult {
    let fixture = PluginFixture::new()?;
    fixture.install_plugin(SKILL)?;
    fixture.enable_plugin(true)?;
    fixture.observe();
    fixture.import(SKILL)?;
    assert!(!fixture.has_claude_copy());

    std::fs::remove_dir_all(fixture.home.join(".claude/plugins"))?;
    fixture.observe();
    assert!(fixture.has_claude_copy());
    Ok(())
}

const DESIGN_SKILL: &str =
    "---\nname: frontend-design\ndescription: Designs frontends\n---\n\n# Design\n";
const DESIGN_MANIFEST: &str = r#"{"name": "frontend-design", "version": "1.0.0"}"#;
const DESIGN_FILES: [(&str, &str); 2] = [
    (".claude-plugin/plugin.json", DESIGN_MANIFEST),
    ("skills/frontend-design/SKILL.md", DESIGN_SKILL),
];
const DESIGN_AGENT: (&str, &str) = (
    "agents/design-reviewer.md",
    "---\nname: design-reviewer\ndescription: Reviews designs\n---\n\nReview the design.\n",
);
const DESIGN_COMMAND: (&str, &str) = (
    "commands/ship-design.md",
    "---\ndescription: Ship the design\n---\n\nShip it.\n",
);

impl PluginFixture {
    fn install_official_plugin(&self, files: &[(&str, &str)]) -> TestResult {
        let plugins = self.home.join(".claude/plugins");
        let folder = plugins.join("cache/claude-plugins-official/frontend-design/1.0.0");
        for (path, text) in files {
            Self::write(&folder.join(path), text)?;
        }
        Self::write(
            &plugins.join("known_marketplaces.json"),
            r#"{"claude-plugins-official": {"source": {"source": "github", "repo": "anthropics/claude-plugins-official"}}}"#,
        )?;
        Self::write(
            &plugins.join("installed_plugins.json"),
            &format!(
                "{{\"version\": 2, \"plugins\": {{\"frontend-design@claude-plugins-official\": \
                 [{{\"scope\": \"user\", \"installPath\": {:?}}}]}}}}",
                folder.display().to_string()
            ),
        )?;
        Self::write(
            &self.home.join(".claude/settings.json"),
            r#"{"enabledPlugins": {"frontend-design@claude-plugins-official": true}}"#,
        )
    }

    fn uninstall_official_plugin(&self) -> TestResult {
        Self::write(
            &self.home.join(".claude/plugins/installed_plugins.json"),
            r#"{"version": 2, "plugins": {}}"#,
        )?;
        Self::write(
            &self.home.join(".claude/settings.json"),
            r#"{"enabledPlugins": {}}"#,
        )
    }

    fn install_official_from_marketplace(
        &self,
        files: &[(&str, &str)],
    ) -> TestResult<
        Vec<(
            domain::resource::ResourceKind,
            domain::identifiers::ResourceId,
        )>,
    > {
        use domain::upstream::{
            CommitId, ProposedSource, UpstreamFile, UpstreamSnapshot, UpstreamSourceKind,
        };
        use engine::upstream::{ReviewedMember, ReviewedUpstream, UpstreamAnswer, UpstreamQuery};
        let repository = "https://github.com/anthropics/claude-plugins-official";
        let kind = UpstreamSourceKind::Marketplace {
            catalog: ProposedSource::parse(repository, None, None)?,
            plugin: domain::upstream::UpstreamName::parse("frontend-design")?,
            location: ProposedSource::parse(repository, None, Some("plugins/frontend-design"))?,
            definition: None,
        };
        let snapshot = UpstreamSnapshot::new(
            CommitId::parse(&"a".repeat(40))?,
            files
                .iter()
                .map(|(path, content)| UpstreamFile {
                    path: (*path).to_owned(),
                    content: content.as_bytes().to_vec(),
                    executable: false,
                })
                .collect(),
        )?;
        let CommandResult::Upstream { answer } = self
            .harness
            .runtime
            .execute(LibraryCommand::ReadUpstream {
                generation: self.harness.coordinator().current_generation()?,
                query: UpstreamQuery::PreviewInstall {
                    kind: kind.clone(),
                    snapshot: Box::new(snapshot.clone()),
                    project_id: None,
                },
            })
            .map_err(|failure| failure.detail)?
        else {
            return Err("upstream read returned another result".into());
        };
        let UpstreamAnswer::PreviewInstall(preview) = *answer else {
            return Err("not a preview".into());
        };
        let members = preview
            .members
            .into_iter()
            .map(|member| {
                let preview = member.preview.map_err(|refusal| refusal.to_string())?;
                Ok(ReviewedMember {
                    upstream_path: member.upstream_path,
                    review: engine::install_preview::ReviewedInstall {
                        bundle_digest: Some(preview.bundle_digest),
                        project_id: preview.project_id,
                        ..engine::install_preview::ReviewedInstall::default()
                    },
                    choice: engine::upstream::MemberChoice::Install,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        mutate(
            &self.harness,
            engine::mutations::LibraryMutation::InstallFromUpstream {
                kind: kind.clone(),
                snapshot: Box::new(snapshot.clone()),
                reviewed: Box::new(ReviewedUpstream {
                    kind,
                    base_pin: None,
                    commit: snapshot.commit.clone(),
                    upstream_digest: snapshot.upstream_digest,
                    members,
                    request_id: None,
                    project_id: None,
                    origin: engine::upstream::InstallOrigin::Reviewed,
                }),
            },
        )?;
        self.harness.runtime.run_until_idle();
        let snapshot =
            storage::library_store::LibraryStore::open(self.root.path().join("library"))?
                .authoritative_snapshot()?;
        Ok(snapshot
            .resources
            .into_iter()
            .map(|resource| (resource.kind, resource.id.clone()))
            .collect())
    }

    fn receipt_harnesses(detail: &engine::read_models::ResourceDetail) -> Vec<HarnessId> {
        detail
            .installation_receipts
            .iter()
            .map(|receipt| receipt.harness)
            .collect()
    }

    fn has_claude_design_copy(&self) -> bool {
        std::fs::symlink_metadata(
            self.home
                .join(".claude/skills/kitling/skills/frontend-design"),
        )
        .is_ok()
    }
}

#[test]
fn an_uninstalled_marketplace_plugin_restores_delivery_of_its_member() -> TestResult {
    let fixture = PluginFixture::new()?;
    fixture.install_official_plugin(&DESIGN_FILES)?;
    fixture.observe();
    let installed = fixture.install_official_from_marketplace(&DESIGN_FILES)?;
    let resource_id = installed_of(&installed, domain::resource::ResourceKind::Skill)?;
    assert!(
        !fixture.has_claude_design_copy(),
        "Claude Code loads it from the plugin"
    );
    assert!(
        !fixture
            .plain_detail(&resource_id)?
            .plugin_provided
            .is_empty(),
        "the plugin provides the Claude Code user Target"
    );

    fixture.uninstall_official_plugin()?;
    fixture.observe();
    let detail = fixture.plain_detail(&resource_id)?;
    assert!(
        detail.plugin_provided.is_empty(),
        "no plugin provides it any more: {:?}",
        detail.plugin_provided
    );
    assert!(
        fixture.has_claude_design_copy(),
        "Kitling delivers it to Claude Code; receipts: {:?}",
        detail.installation_receipts
    );
    Ok(())
}

fn installed_of(
    installed: &[(
        domain::resource::ResourceKind,
        domain::identifiers::ResourceId,
    )],
    kind: domain::resource::ResourceKind,
) -> TestResult<domain::identifiers::ResourceId> {
    installed
        .iter()
        .find(|(installed, _)| *installed == kind)
        .map(|(_, id)| id.clone())
        .ok_or_else(|| format!("no {kind:?} installed").into())
}

#[test]
fn an_enabled_plugins_agent_and_command_are_not_delivered_to_claude_code_again() -> TestResult {
    use domain::resource::ResourceKind;
    let fixture = PluginFixture::new()?;
    let files = [
        DESIGN_FILES[0],
        DESIGN_FILES[1],
        DESIGN_AGENT,
        DESIGN_COMMAND,
    ];
    fixture.install_official_plugin(&files)?;
    fixture.observe();
    let installed = fixture.install_official_from_marketplace(&files)?;
    for kind in [ResourceKind::Agent, ResourceKind::Command] {
        let resource_id = installed_of(&installed, kind)?;
        let detail = fixture.plain_detail(&resource_id)?;
        let provided = detail
            .plugin_provided
            .iter()
            .map(|provided| (provided.target_id.clone(), provided.plugin.as_str()))
            .collect::<Vec<_>>();
        assert_eq!(
            provided,
            [(
                claude_user_target(&detail).ok_or("no Claude Code target")?,
                "frontend-design"
            )],
            "{kind:?}"
        );
        let expected_before: &[HarnessId] = match kind {
            ResourceKind::Agent => &[HarnessId::Codex],
            ResourceKind::Command => &[],
            _ => unreachable!(),
        };
        assert_eq!(
            PluginFixture::receipt_harnesses(&detail),
            expected_before,
            "{kind:?}: never delivered to Claude Code while the plugin provides it"
        );
    }

    fixture.uninstall_official_plugin()?;
    fixture.observe();
    for kind in [ResourceKind::Agent, ResourceKind::Command] {
        let detail = fixture.plain_detail(&installed_of(&installed, kind)?)?;
        assert!(detail.plugin_provided.is_empty(), "{kind:?}");
        let mut harnesses = PluginFixture::receipt_harnesses(&detail);
        harnesses.sort();
        let expected_after: &[HarnessId] = match kind {
            ResourceKind::Agent => &[HarnessId::ClaudeCode, HarnessId::Codex],
            ResourceKind::Command => &[HarnessId::ClaudeCode],
            _ => unreachable!(),
        };
        assert_eq!(
            harnesses, expected_after,
            "{kind:?}: Kitling delivers it to Claude Code now"
        );
    }
    Ok(())
}

fn deletion_plan(
    fixture: &PluginFixture,
    detail: &engine::read_models::ResourceDetail,
) -> TestResult<engine::insights::deletion::ResourceDeletionPlan> {
    match fixture
        .harness
        .runtime
        .execute(LibraryCommand::PrepareResourceDeletion {
            generation: fixture.harness.coordinator().current_generation()?,
            resource_id: detail.resource.id.clone(),
            precondition: detail.precondition(),
        })
        .map_err(|failure| failure.detail)?
    {
        CommandResult::ResourceDeletionPlan { plan, .. } => Ok(plan),
        _ => Err("deletion plan returned another result".into()),
    }
}

fn codex_receipt(
    detail: &engine::read_models::ResourceDetail,
) -> Option<&domain::installation::InstallationReceipt> {
    detail
        .installation_receipts
        .iter()
        .find(|receipt| receipt.harness == HarnessId::Codex)
}

fn codex_user_target(detail: &engine::read_models::ResourceDetail) -> Option<String> {
    detail
        .targets
        .iter()
        .find(|target| {
            target.harness == HarnessId::Codex && target.scope == domain::resource::Scope::User
        })
        .map(|target| target.id.to_string())
}

#[test]
fn kitlings_copy_for_a_provided_target_is_removed_only_by_a_reviewed_removal() -> TestResult {
    let fixture = PluginFixture::with_configuration(&HarnessConfiguration::new(
        true,
        [HarnessId::ClaudeCode],
    ))?;
    fixture.install_plugin(SKILL)?;
    fixture.enable_plugin(false)?;
    fixture.observe();
    let resource_id = fixture.import(SKILL)?;
    assert!(fixture.has_claude_copy());

    // Enabling the plugin later never deletes Kitling's copy by itself.
    fixture.enable_plugin(true)?;
    fixture.observe();
    assert!(
        fixture.has_claude_copy(),
        "automatic plans never remove files"
    );
    let detail = fixture.detail(&resource_id)?;
    let target = claude_user_target(&detail).ok_or("no target")?;
    assert!(detail.plugin_providing(&target).is_some());
    let receipt = PluginFixture::claude_receipt(&detail).ok_or("no Claude receipt")?;

    assert_eq!(
        detail.removable_copy(&target).map(|copy| &copy.id),
        Some(&receipt.id)
    );

    // The reviewed removal, authorised by the copy's receipt.
    let plan = deletion_plan(&fixture, &detail)?;
    let removal = plan
        .receipt_removal(receipt.id.as_str())
        .ok_or("the copy has no removal of its own")?;
    mutate(
        &fixture.harness,
        engine::mutations::LibraryMutation::RemoveAvailability {
            plan: Box::new(removal),
        },
    )?;
    assert!(!fixture.has_claude_copy());
    let detail = fixture.detail(&resource_id)?;
    assert!(PluginFixture::claude_receipt(&detail).is_none());

    // And it is not delivered again while the plugin provides it.
    fixture.add_project("later")?;
    assert!(!fixture.has_claude_copy());
    Ok(())
}

#[test]
fn an_install_does_not_recreate_a_missing_copy_at_a_provided_target() -> TestResult {
    let fixture = PluginFixture::with_configuration(&HarnessConfiguration::new(
        true,
        [HarnessId::ClaudeCode],
    ))?;
    fixture.install_plugin(SKILL)?;
    fixture.enable_plugin(false)?;
    fixture.observe();
    let resource_id = fixture.import(SKILL)?;
    assert!(fixture.has_claude_copy());
    fixture.enable_plugin(true)?;
    fixture.observe();

    let detail = fixture.detail(&resource_id)?;
    let target = detail
        .targets
        .iter()
        .find(|target| Some(target.id.to_string()) == claude_user_target(&detail))
        .ok_or("no target")?
        .clone();
    let prepare = || {
        fixture
            .harness
            .runtime
            .execute(LibraryCommand::PrepareInstallPlan {
                generation: fixture.harness.coordinator().current_generation()?,
                resource_id: resource_id.clone(),
                target_id: target.id.to_string(),
                expected_target_root: target
                    .install_root(domain::resource::ResourceKind::Skill)
                    .to_string_lossy()
                    .into_owned(),
                precondition: detail.precondition(),
                targets: None,
            })
            .map_err(|failure| Box::<dyn std::error::Error>::from(failure.detail))
    };
    assert!(
        matches!(prepare(), Ok(CommandResult::TargetInstallPlan { .. })),
        "updating the copy still there is allowed"
    );

    std::fs::remove_dir_all(fixture.claude_copy())?;
    let refused = prepare();
    assert!(
        matches!(&refused, Err(error) if error.to_string().contains("provided_by_plugin")),
        "{refused:?}"
    );
    Ok(())
}

#[test]
fn before_the_first_observation_nothing_is_delivered_to_plugin_harnesses() -> TestResult {
    let root = tempfile::tempdir()?;
    let home = root.path().canonicalize()?.join("home");
    let library = root.path().join("library");
    std::fs::create_dir_all(home.join(".claude"))?;
    std::fs::create_dir_all(home.join(".codex"))?;
    std::fs::create_dir_all(&library)?;
    crate::test_support::install_test_harness_stubs_for_home(&home)?;
    let location = storage::library_location::resolve_library_location(&library)?;
    let runtime = LibraryRuntime::open(
        location,
        linked_configuration(),
        HarnessEnvironment::for_home(&home),
    )?;
    // The create runs on the write lane before the maintenance lane reads any plugin record.
    let harness = CreateHarness { runtime };
    let outcome = harness.create(skill_input(domain::resource::InvocationPolicy::default()));
    let ExecutionOutcome::Write(WriteOutcome::Mutation {
        update: LibraryMutationUpdate::Completed { delivery, .. },
        ..
    }) = outcome
    else {
        return Err("create did not complete".into());
    };
    assert_eq!(
        delivery.as_deref(),
        Some(&CreatedResourceDelivery::AwaitingPluginCheck),
        "every Target waits for the first observation, and the create says so"
    );
    let copies = [
        home.join(".claude/skills/kitling/skills/instant-skill/SKILL.md"),
        home.join(".agents/skills/instant-skill/SKILL.md"),
    ];
    assert!(copies.iter().all(|copy| !copy.exists()));

    // The observation finds no plugin and reconciles what waited.
    harness.runtime.request_plugin_observation();
    harness.runtime.run_until_idle();
    assert!(copies.iter().all(|copy| copy.exists()));
    Ok(())
}

#[test]
fn with_automatic_checks_off_startup_does_not_deliver_to_a_provided_target() -> TestResult {
    let mut fixture =
        PluginFixture::with_configuration(&HarnessConfiguration::new(true, [HarnessId::Codex]))?;
    fixture.install_plugin(SKILL)?;
    fixture.enable_plugin(true)?;
    fixture.import(SKILL)?;
    assert!(fixture.has_codex_copy() && !fixture.has_claude_copy());

    // The app opens again with Claude Code active; only the startup pass and the plugin
    // observation the app asks for at open run.
    fixture.reopen_unobserved(&linked_configuration());
    fixture.harness.runtime.request_plugin_observation();
    assert!(
        fixture
            .harness
            .scheduler()
            .enqueue_all_harness_reconciliation()
    );
    fixture.harness.runtime.run_until_idle();
    assert!(
        !fixture.has_claude_copy(),
        "Claude Code loads it from the plugin"
    );
    assert!(fixture.has_codex_copy());
    Ok(())
}

/// A plugin record is a plugin watch root, never a source root: its change asks only for the
/// stamp-cached plugin observation, which reconciles every Resource when what plugins provide
/// changed.
#[test]
fn a_changed_plugin_record_is_watched_observed_and_reconciled() -> TestResult {
    let fixture = PluginFixture::new()?;
    fixture.install_plugin(SKILL)?;
    fixture.enable_plugin(true)?;
    fixture.observe();
    fixture.import(SKILL)?;
    assert!(!fixture.has_claude_copy());

    let settings = fixture.home.join(".claude/settings.json");
    let environment = HarnessEnvironment::for_home(&fixture.home);
    let plugin_roots =
        harnesses::plugins::plugin_watch_roots(&environment, &[HarnessId::ClaudeCode], &[]);
    assert!(plugin_roots.contains(&settings), "{plugin_roots:?}");
    let source_roots = harnesses::discovery::discovery_watch_roots_for_harnesses(
        &environment,
        &[],
        [HarnessId::ClaudeCode],
    );
    assert!(
        !source_roots
            .iter()
            .any(|root| plugin_roots.iter().any(|plugin| plugin.starts_with(root))),
        "no plugin record is below a source root: {source_roots:?}"
    );

    fixture.enable_plugin(false)?;
    assert!(fixture.harness.scheduler().enqueue_plugin_observation());
    fixture.harness.runtime.run_until_idle();
    assert!(
        fixture.has_claude_copy(),
        "the disabled plugin restores delivery"
    );
    Ok(())
}

#[test]
fn a_superseded_observations_change_is_reconciled_by_the_retry() -> TestResult {
    let fixture = PluginFixture::new()?;
    fixture.install_plugin(SKILL)?;
    fixture.enable_plugin(true)?;
    fixture.observe();
    fixture.import(SKILL)?;
    assert!(!fixture.has_claude_copy());

    // The observation runs, but its result is dropped as a superseded one would be.
    fixture.enable_plugin(false)?;
    let _ = fixture
        .harness
        .coordinator()
        .execute(LibraryCommand::ObserveSources {
            generation: fixture.harness.coordinator().current_generation()?,
            request: SourceRefreshRequest::full_scan(),
        });
    assert!(!fixture.has_claude_copy());

    // The retry finds nothing new to read, yet reconciles the change.
    fixture.observe();
    assert!(fixture.has_claude_copy());
    Ok(())
}

/// A Project's settings count only once the user trusts it: an untrusted Project's `false` is
/// ignored, a trusted one's keeps Kitling's user copy.
#[test]
fn only_a_trusted_projects_settings_decide() -> TestResult {
    let fixture = PluginFixture::new()?;
    fixture.install_plugin(SKILL)?;
    fixture.enable_plugin(true)?;
    fixture.observe();
    fixture.import(SKILL)?;
    fixture.add_project("app")?;
    let project = fixture.root.path().join("app");
    PluginFixture::write(
        &project.join(".claude/settings.local.json"),
        "{\"enabledPlugins\": {\"acme-tools@acme\": false}}",
    )?;
    fixture.observe();
    assert!(
        !fixture.has_claude_copy(),
        "the untrusted Project's settings are ignored"
    );

    fixture.trust_project("app")?;
    fixture.observe();
    assert!(
        fixture.has_claude_copy(),
        "in the trusted Project Claude Code does not load the plugin"
    );
    Ok(())
}

#[test]
fn a_modified_copy_at_a_provided_target_is_not_removable_and_stays_visible() -> TestResult {
    let fixture = PluginFixture::with_configuration(&HarnessConfiguration::new(
        true,
        [HarnessId::ClaudeCode],
    ))?;
    fixture.install_plugin(SKILL)?;
    fixture.enable_plugin(false)?;
    fixture.observe();
    let resource_id = fixture.import(SKILL)?;
    fixture.enable_plugin(true)?;
    fixture.observe();
    let target = claude_user_target(&fixture.detail(&resource_id)?).ok_or("no target")?;
    assert!(
        fixture
            .detail(&resource_id)?
            .removable_copy(&target)
            .is_some()
    );

    std::fs::write(fixture.claude_copy().join("SKILL.md"), EDITED_SKILL)?;
    fixture.observe();
    let detail = fixture.detail(&resource_id)?;
    assert!(detail.plugin_providing(&target).is_some());
    assert!(
        detail.removable_copy(&target).is_none(),
        "a modified copy is not removable"
    );
    assert!(
        detail
            .plugin_copy_removal(&deletion_plan(&fixture, &detail)?, &target)
            .is_none()
    );
    let receipt = PluginFixture::claude_receipt(&detail).ok_or("no Claude receipt")?;
    assert_eq!(
        receipt.status,
        domain::installation::InstallationStatus::Modified
    );
    assert!(
        !detail.copy_superseded_by_plugin(receipt),
        "the user's edit still asks for review"
    );
    Ok(())
}

/// A plugin observation is not skipped because a source observation was asked for with it:
/// when the source observation fails, the plugin one still runs. One that keeps failing is
/// retried with backoff, and after a few failures the Library stops waiting for plugins, so
/// what waited is delivered rather than deferred for the whole session.
#[test]
fn a_failing_observation_is_retried_and_then_stops_deferring_delivery() -> TestResult {
    let root = tempfile::tempdir()?;
    let home = root.path().canonicalize()?.join("home");
    let library = root.path().join("library");
    std::fs::create_dir_all(home.join(".claude"))?;
    std::fs::create_dir_all(home.join(".codex"))?;
    std::fs::create_dir_all(&library)?;
    crate::test_support::install_test_harness_stubs_for_home(&home)?;
    let runtime = LibraryRuntime::open(
        storage::library_location::resolve_library_location(&library)?,
        linked_configuration(),
        HarnessEnvironment::for_home(&home),
    )?;
    let harness = CreateHarness { runtime };
    let _ = harness.create(skill_input(domain::resource::InvocationPolicy::default()));
    let copies = [
        home.join(".claude/skills/kitling/skills/instant-skill/SKILL.md"),
        home.join(".agents/skills/instant-skill/SKILL.md"),
    ];
    assert!(copies.iter().all(|copy| !copy.exists()), "deferred");

    // Both observations read the Project trust records, which are now unreadable.
    let index = rusqlite::Connection::open(library.join("workspace.db"))?;
    let schema: String = index.query_row(
        "SELECT sql FROM sqlite_master WHERE name = 'project_trust'",
        [],
        |row| row.get(0),
    )?;
    index.execute_batch("DROP TABLE project_trust")?;
    assert!(
        harness
            .scheduler()
            .enqueue_reconcile_sources(SourceRefreshRequest::full_scan())
    );
    harness.runtime.request_plugin_observation();
    let started = std::time::Instant::now();
    harness.runtime.run_until_idle();
    assert!(
        started.elapsed() >= std::time::Duration::from_millis(1_750),
        "each retry waited longer than the last"
    );
    assert!(harness.runtime.plugins_observed(), "it stopped waiting");
    assert_eq!(
        harness.scheduler().plugin_changes().failures(),
        library_backend::plugin_cache::MAX_PLUGIN_OBSERVATION_FAILURES
    );

    // Once the index reads again, nothing counts as provided: what waited is delivered.
    index.execute_batch(&schema)?;
    assert!(harness.scheduler().enqueue_all_harness_reconciliation());
    harness.runtime.run_until_idle();
    assert!(
        copies.iter().all(|copy| copy.exists()),
        "what waited is delivered"
    );
    Ok(())
}

#[test]
fn a_slow_retry_after_the_fallback_commits_the_real_inventory_and_reconciles() -> TestResult {
    use crate::execution::maintenance::{plugin_fallback_retry, requeue_plugin_fallback_retry};
    let mut fixture = PluginFixture::new()?;
    fixture.reopen_unobserved(&linked_configuration());
    assert!(!fixture.harness.runtime.plugins_observed());
    let scheduler = fixture.harness.scheduler();
    assert_eq!(plugin_fallback_retry(scheduler), None);

    // Observations read the Project trust records, which are unreadable until the fallback.
    let index = rusqlite::Connection::open(fixture.root.path().join("library/workspace.db"))?;
    let schema: String = index.query_row(
        "SELECT sql FROM sqlite_master WHERE name = 'project_trust'",
        [],
        |row| row.get(0),
    )?;
    index.execute_batch("DROP TABLE project_trust")?;
    fixture.harness.runtime.request_plugin_observation();
    fixture.harness.runtime.run_until_idle();
    assert!(fixture.harness.runtime.plugins_observed(), "it fell back");
    index.execute_batch(&schema)?;

    // During the fallback nothing counts as provided, so the copy is delivered.
    fixture.install_plugin(SKILL)?;
    fixture.enable_plugin(true)?;
    let resource_id = fixture.import(SKILL)?;
    assert!(fixture.has_claude_copy(), "the fallback delivered a copy");

    let delay = plugin_fallback_retry(scheduler).ok_or("no slow retry")?;
    assert!(
        (std::time::Duration::from_secs(30)..=std::time::Duration::from_secs(60)).contains(&delay),
        "{delay:?}"
    );
    assert_eq!(
        plugin_fallback_retry(scheduler),
        None,
        "one slow retry at a time"
    );
    // The slow retry's timer fires.
    requeue_plugin_fallback_retry(scheduler);
    fixture.harness.runtime.run_until_idle();

    let detail = fixture.detail(&resource_id)?;
    assert!(
        detail
            .plugin_providing(&claude_user_target(&detail).ok_or("no target")?)
            .is_some(),
        "the real inventory committed and reconciled"
    );
    assert!(
        fixture.has_claude_copy(),
        "the duplicate is not auto-deleted"
    );
    assert_eq!(
        plugin_fallback_retry(scheduler),
        None,
        "no slow retry once observed"
    );
    Ok(())
}

#[test]
fn a_list_read_before_the_first_observation_is_refreshed_by_it() -> TestResult {
    let mut fixture = PluginFixture::new()?;
    fixture.install_plugin(SKILL)?;
    fixture.enable_plugin(true)?;
    fixture.reopen_unobserved(&linked_configuration());
    let scheduler = fixture.harness.scheduler();
    let page = fixture
        .harness
        .runtime
        .execute(LibraryCommand::ReadResourcePage {
            generation: fixture.harness.coordinator().current_generation()?,
            request: engine::queries::ResourcePageRequest::new(0, 50, "", None),
        });
    assert!(matches!(page, Ok(CommandResult::Page { .. })));
    assert!(!crate::execution::maintenance::plugin_display_changed(
        scheduler
    ));

    fixture.harness.runtime.request_plugin_observation();
    fixture.harness.runtime.run_until_idle();
    assert!(fixture.harness.runtime.plugins_observed());
    assert!(
        crate::execution::maintenance::plugin_display_changed(scheduler),
        "the list that peeked is shown again"
    );
    Ok(())
}

fn spans_opened(run: impl FnOnce()) -> Vec<String> {
    use tracing_subscriber::{layer::SubscriberExt, registry::LookupSpan};
    #[derive(Clone, Default)]
    struct Names(std::sync::Arc<std::sync::Mutex<Vec<String>>>);
    impl<S> tracing_subscriber::Layer<S> for Names
    where
        S: tracing::Subscriber + for<'a> LookupSpan<'a>,
    {
        fn on_new_span(
            &self,
            attributes: &tracing::span::Attributes<'_>,
            _id: &tracing::span::Id,
            _context: tracing_subscriber::layer::Context<'_, S>,
        ) {
            if let Ok(mut names) = self.0.lock() {
                names.push(attributes.metadata().name().to_owned());
            }
        }
    }
    // A second dispatcher keeps callsite interest per thread (see the scheduler's span tests).
    let _second_dispatcher = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    let names = Names::default();
    tracing::subscriber::with_default(tracing_subscriber::registry().with(names.clone()), run);
    names.0.lock().map_or_default(|names| names.clone())
}

/// Reconciliation and protocol reads never build a deletion plan (which inspects every copy
/// and native source of the Resource); only the app's detail view reviews Kitling's copies at
/// provided Targets.
#[test]
fn reconciliation_and_plain_reads_build_no_deletion_plan() -> TestResult {
    let fixture = PluginFixture::with_configuration(&HarnessConfiguration::new(
        true,
        [HarnessId::ClaudeCode],
    ))?;
    fixture.install_plugin(SKILL)?;
    fixture.enable_plugin(false)?;
    fixture.observe();
    let resource_id = fixture.import(SKILL)?;
    fixture.enable_plugin(true)?;
    fixture.observe();
    assert!(
        fixture.has_claude_copy(),
        "Kitling's copy at a provided Target"
    );

    let plan_span = "library.resource_deletion_plan";
    let mut plain = None;
    let opened = spans_opened(|| {
        assert!(
            fixture
                .harness
                .scheduler()
                .enqueue_all_harness_reconciliation()
        );
        fixture.harness.runtime.run_until_idle();
        plain = Some(fixture.plain_detail(&resource_id));
    });
    assert!(!opened.iter().any(|name| name == plan_span), "{opened:?}");
    assert!(plain.ok_or("no read")??.removable_copies.is_empty());

    let mut reviewed = None;
    let opened = spans_opened(|| reviewed = Some(fixture.detail(&resource_id)));
    assert!(
        opened.iter().any(|name| name == plan_span),
        "the detail view reviews"
    );
    assert!(!reviewed.ok_or("no read")??.removable_copies.is_empty());
    Ok(())
}

#[test]
fn a_reverted_copy_at_a_provided_target_reads_in_sync_and_removable() -> TestResult {
    let fixture = PluginFixture::with_configuration(&HarnessConfiguration::new(
        true,
        [HarnessId::ClaudeCode],
    ))?;
    fixture.install_plugin(SKILL)?;
    fixture.enable_plugin(false)?;
    fixture.observe();
    let resource_id = fixture.import(SKILL)?;
    fixture.enable_plugin(true)?;
    fixture.observe();
    let entrypoint = fixture.claude_copy().join("SKILL.md");
    let original = std::fs::read(&entrypoint)?;

    std::fs::write(&entrypoint, EDITED_SKILL)?;
    fixture.observe();
    let detail = fixture.detail(&resource_id)?;
    let target = claude_user_target(&detail).ok_or("no target")?;
    let receipt = PluginFixture::claude_receipt(&detail).ok_or("no Claude receipt")?;
    assert_eq!(
        receipt.status,
        domain::installation::InstallationStatus::Modified
    );
    assert!(detail.removable_copy(&target).is_none());

    std::fs::write(&entrypoint, &original)?;
    fixture.observe();
    let detail = fixture.detail(&resource_id)?;
    let receipt = PluginFixture::claude_receipt(&detail).ok_or("no Claude receipt")?;
    assert_eq!(
        receipt.status,
        domain::installation::InstallationStatus::InSync
    );
    assert!(detail.copy_superseded_by_plugin(receipt));
    assert_eq!(
        detail.removable_copy(&target).map(|copy| &copy.id),
        Some(&receipt.id)
    );
    Ok(())
}

/// A create says plugins provide it only when they account for every active Target; one the
/// user excluded keeps the outcome it had without plugins.
#[test]
fn a_create_is_provided_by_plugin_only_when_every_active_target_is() -> TestResult {
    let fixture = PluginFixture::new()?;
    fixture.observe();
    let resource_id = fixture.import(SKILL)?;
    let mut detail = fixture.plain_detail(&resource_id)?;
    let claude = claude_user_target(&detail).ok_or("no Claude Code target")?;
    let codex = codex_user_target(&detail).ok_or("no Codex target")?;
    let request =
        crate::reconciliation_request::HarnessReconciliationRequest::resource(resource_id);
    let active = [HarnessId::ClaudeCode, HarnessId::Codex];
    let provide = |target: &str| engine::read_models::PluginProvidedTarget {
        target_id: target.to_owned(),
        plugin: "acme-tools".to_owned(),
        marketplace_repository: None,
        plugin_id: None,
        switch: None,
        from: None,
    };
    let outcome = |detail: &engine::read_models::ResourceDetail| {
        crate::execution::created_delivery::undelivered(detail, &request, &active)
    };

    detail.plugin_provided = vec![provide(&claude), provide(&codex)];
    assert_eq!(outcome(&detail), CreatedResourceDelivery::ProvidedByPlugin);

    detail.plugin_provided = vec![provide(&claude)];
    detail.plugin_deferred = vec![codex.clone()];
    assert_eq!(
        outcome(&detail),
        CreatedResourceDelivery::AwaitingPluginCheck,
        "the rest waits for the plugin check"
    );

    detail.plugin_deferred.clear();
    detail.excluded_target_ids = vec![codex];
    assert_eq!(
        outcome(&detail),
        CreatedResourceDelivery::NoCompatibleHarness,
        "an excluded Target keeps the outcome it had without plugins"
    );

    detail.excluded_target_ids.clear();
    detail.withheld_by_project = true;
    assert_eq!(
        outcome(&detail),
        CreatedResourceDelivery::NoCompatibleHarness
    );
    Ok(())
}

#[test]
fn a_later_reconciliation_keeps_an_edit_taken_in_from_a_harness() -> TestResult {
    let fixture = PluginFixture::new()?;
    fixture.observe();
    let resource_id = fixture.import(SKILL)?;
    fixture.observe();
    let codex_copy = fixture.home.join(".agents/skills/release-notes/SKILL.md");
    let edited = EDITED_SKILL;
    std::fs::write(&codex_copy, edited)?;
    fixture.observe();
    fixture.add_project("other")?;
    fixture.harness.runtime.run_until_idle();

    let delivered = std::fs::read_to_string(&codex_copy)?;
    assert!(delivered.contains("# My edit"), "{delivered}");
    assert!(!delivered.contains("allowed-tools"), "{delivered}");
    let detail = fixture.plain_detail(&resource_id)?;
    assert!(matches!(
        detail.head_origin,
        Some(domain::revision::RevisionOrigin::EditedInHarness {
            harness: domain::harness::HarnessId::Codex,
            ..
        })
    ));
    assert_eq!(
        codex_receipt(&detail).ok_or("no Codex receipt")?.status,
        domain::installation::InstallationStatus::InSync
    );
    Ok(())
}

const COMMIT: &str = "f8c5e7a1dcb71b10cb74586224b5401f3de5db28";

impl PluginFixture {
    fn install_git_plugin(&self, text: &str) -> TestResult {
        let plugins = self.home.join(".claude/plugins");
        let folder = plugins.join("cache/acme/acme-tools/1.0.0");
        Self::write(&folder.join("skills/release-notes/SKILL.md"), text)?;
        let clone = plugins.join("marketplaces/acme");
        Self::write(
            &clone.join(".claude-plugin/marketplace.json"),
            r#"{"name": "acme", "plugins": [{"name": "acme-tools", "source": "./plugins/acme-tools"}]}"#,
        )?;
        Self::write(
            &plugins.join("known_marketplaces.json"),
            &serde_json::json!({
                "acme": {
                    "source": { "source": "github", "repo": "acme/tools" },
                    "installLocation": clone,
                }
            })
            .to_string(),
        )?;
        Self::write(
            &plugins.join("installed_plugins.json"),
            &serde_json::json!({
                "version": 2,
                "plugins": {
                    "acme-tools@acme": [{
                        "scope": "user",
                        "installPath": folder,
                        "gitCommitSha": COMMIT,
                    }]
                }
            })
            .to_string(),
        )?;
        self.enable_plugin(true)
    }

    /// Tracks the Library's git references in a cache whose `git` can't be found, so any fetch
    /// would fail and show.
    fn track_git(&self) -> std::sync::Arc<crate::git::sources::GitSources> {
        let git = std::sync::Arc::new(crate::git::sources::GitSources::with_locator(
            Some(self.root.path().join("git-cache")),
            Box::new(|| Err(crate::git::GitError::Missing)),
        ));
        self.harness
            .runtime
            .track_source_references(std::sync::Arc::clone(&git));
        git
    }
}

#[test]
fn an_installed_plugin_is_brought_in_locally_and_delivered_elsewhere() -> TestResult {
    let fixture = PluginFixture::new()?;
    let git = fixture.track_git();
    fixture.install_git_plugin(SKILL)?;

    fixture.observe();

    let sources = crate::sources::source_statuses(&fixture.harness.runtime)
        .map_err(|failure| failure.detail)?;
    let [source] = sources.as_slice() else {
        return Err(format!("expected one source: {sources:?}").into());
    };
    assert_eq!(source.source.pin.commit.as_str(), COMMIT);
    assert!(
        engine::upstream::due_sources(&sources, storage::library_store::file_approvals::now_ms())
            .is_empty(),
        "no check is due at once"
    );
    assert!(
        fixture.has_codex_copy(),
        "other harnesses get it from Kitling"
    );
    assert!(
        !fixture.has_claude_copy(),
        "Claude Code keeps loading the plugin's own"
    );
    assert!(!git.looked_for_git(), "no git ran");
    assert!(
        fixture
            .root
            .path()
            .join("git-cache/referenced")
            .read_dir()?
            .next()
            .is_some(),
        "the Library's references are recorded"
    );
    Ok(())
}

/// With bringing in plugins turned off in Kitling's settings, an installed plugin stays out of
/// the Library, and Claude Code's settings and files are never touched.
#[test]
fn turned_off_an_installed_plugin_stays_out() -> TestResult {
    let fixture = PluginFixture::new()?;
    fixture.install_git_plugin(SKILL)?;
    let settings = crate::preferences::preference_file_path_in(&fixture.home);
    PluginFixture::write(
        &settings,
        "version=11\nlifecycle=complete\nautomatic_source_checks=true\nlaunch_at_login=false\n\
         harness_configuration_confirmed=true\nenabled_harnesses_mask=3\n\
         adopt_harness_plugins=false\ndismissed_announcement_id=0\n",
    )?;
    let records = std::fs::read(fixture.home.join(".claude/plugins/installed_plugins.json"))?;

    fixture.observe();

    assert!(
        crate::sources::source_statuses(&fixture.harness.runtime)
            .map_err(|failure| failure.detail)?
            .is_empty()
    );
    assert!(!fixture.has_codex_copy());
    assert_eq!(
        std::fs::read(fixture.home.join(".claude/plugins/installed_plugins.json"))?,
        records
    );
    Ok(())
}

/// Never-overwrite guard: a Target provided by an enabled harness plugin is never backed up or
/// overwritten by automatic sync even if a copy exists at Kitling's plugin path or is edited.
#[test]
fn plugin_provided_target_is_left_alone_by_automatic_sync() -> TestResult {
    let fixture = PluginFixture::new()?;
    fixture.install_plugin(SKILL)?;
    fixture.enable_plugin(true)?;
    fixture.observe();
    let resource_id = fixture.import(SKILL)?;
    fixture.observe();

    // Write a differing file at Kitling's plugin path for Claude Code and reconcile.
    let kitling_copy = fixture
        .home
        .join(".claude/skills/kitling/skills/release-notes/SKILL.md");
    PluginFixture::write(&kitling_copy, EDITED_SKILL)?;
    assert!(
        fixture
            .harness
            .scheduler()
            .enqueue_harness_reconciliation_request(HarnessReconciliationRequest::all_active())
    );
    fixture.harness.runtime.run_until_idle();

    assert_eq!(
        std::fs::read_to_string(&kitling_copy)?,
        EDITED_SKILL,
        "plugin-provided Target must never be overwritten"
    );
    let mut store =
        storage::library_store::LibraryStore::open(fixture.root.path().join("library"))?;
    assert_eq!(
        store
            .resource_revision_history(resource_id.as_str(), 10)?
            .into_iter()
            .filter(domain::revision::ResourceRevision::is_saved_copy)
            .count(),
        0,
        "plugin-provided Target creates no saved copy"
    );
    Ok(())
}
