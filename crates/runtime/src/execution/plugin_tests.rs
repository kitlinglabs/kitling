//! Harness plugins end to end: fixture plugin records under an isolated
//! harness home decide which Targets automatic delivery skips.

use super::*;
use crate::execution::settle::{HostStay, settle_maintenance};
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

    fn project_id(&self, name: &str) -> TestResult<String> {
        Ok(
            storage::library_store::LibraryStore::open(self.root.path().join("library"))?
                .authoritative_snapshot()?
                .projects
                .into_iter()
                .find(|project| project.name == name)
                .ok_or("no Project")?
                .id,
        )
    }

    /// Closes and reopens the Library the way the app starts: plugins are observed before the
    /// harness folders are scanned, so an edit made while Kitling was closed lands at a Target a
    /// plugin provides by then and is not taken in.
    fn restart(&mut self, configuration: &HarnessConfiguration) {
        self.reopen_unobserved(configuration);
        self.harness.runtime.request_plugin_observation();
        self.harness.runtime.run_until_idle();
        self.observe();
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
        self.import_into(text, None)
    }

    fn import_into(
        &self,
        text: &str,
        project_id: Option<String>,
    ) -> TestResult<domain::identifiers::ResourceId> {
        self.import_folder("release-notes", text, project_id)
    }

    fn import_folder(
        &self,
        name: &str,
        text: &str,
        project_id: Option<String>,
    ) -> TestResult<domain::identifiers::ResourceId> {
        let folder = self.root.path().join("import").join(name);
        Self::write(&folder.join("SKILL.md"), text)?;
        let reviewed = engine::install_preview::ReviewedInstall {
            bundle_digest: Some(harnesses::folder_import::read_folder(&folder)?.digest),
            allowed: Vec::new(),
            declined: Vec::new(),
            excluded_target_ids: Vec::new(),
            request_id: None,
            project_id: project_id.clone(),
        };
        match mutate(
            &self.harness,
            engine::mutations::LibraryMutation::ImportFolder {
                path: folder.display().to_string(),
                project_id,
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

    fn plugin_duplicate_cleanup(
        &self,
    ) -> TestResult<Option<engine::read_models::PluginDuplicateCleanup>> {
        match self
            .harness
            .runtime
            .execute(LibraryCommand::ReadPluginDuplicateCleanup {
                generation: self.harness.coordinator().current_generation()?,
            }) {
            Ok(CommandResult::PluginDuplicateCleanup { cleanup }) => Ok(cleanup),
            Ok(_) => Err("read returned another result".into()),
            Err(failure) => Err(failure.detail.into()),
        }
    }

    fn claude_copy(&self) -> std::path::PathBuf {
        self.home.join(".claude/skills/release-notes")
    }

    fn has_claude_copy(&self) -> bool {
        std::fs::symlink_metadata(self.claude_copy()).is_ok()
    }

    /// Codex has Kitling's copy: by the slug for the person's own Resource, or under
    /// `acme-tools-release-notes` once the Resource is the plugin's member.
    fn has_codex_copy(&self) -> bool {
        ["release-notes", "acme-tools-release-notes"]
            .iter()
            .any(|name| {
                self.home
                    .join(".agents/skills")
                    .join(name)
                    .join("SKILL.md")
                    .exists()
            })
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

#[test]
fn cursor_gets_a_skill_from_claude_codes_plugin_instead_of_kitlings_copy() -> TestResult {
    let fixture = PluginFixture::with_configuration(&HarnessConfiguration::new(
        true,
        [HarnessId::ClaudeCode, HarnessId::Cursor],
    ))?;
    std::fs::create_dir_all(fixture.home.join(".cursor"))?;
    crate::test_support::install_test_harness_stub(&fixture.home, ".cursor")?;
    // Cursor reads Claude Code's folder, so Kitling's one copy there serves both.
    let claude_copy = fixture.claude_copy().join("SKILL.md");
    let cursor_copy = fixture.home.join(".cursor/skills/release-notes");
    let refresh = || {
        assert!(fixture.harness.scheduler().enqueue_refresh());
        fixture.harness.runtime.run_until_idle();
    };
    fixture.install_plugin(SKILL)?;
    fixture.enable_plugin(false)?;
    fixture.observe();
    let resource_id = fixture.import(SKILL)?;
    assert!(claude_copy.exists(), "no plugin gives them the Skill yet");
    assert!(!cursor_copy.exists());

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
    assert!(!claude_copy.exists(), "Kitling's duplicate goes");

    fixture.enable_plugin(false)?;
    fixture.observe();
    assert!(claude_copy.exists(), "Kitling's copy comes back");

    // A changed copy is someone's edit: it stays beside the plugin's.
    std::fs::write(&claude_copy, SKILL.replace("# Notes", "# My notes"))?;
    fixture.enable_plugin(true)?;
    fixture.observe();
    refresh();
    assert!(claude_copy.exists(), "an edited copy stays");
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
        std::fs::symlink_metadata(self.home.join(".claude/skills/frontend-design")).is_ok()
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

/// Cursor reads Claude Code's plugin cache for skills only and runs after it: a second
/// observation used to hand Claude Code that skills-only list, so Kitling delivered its own
/// agent and command copies beside the plugin.
#[test]
fn a_plugin_cursor_also_reads_keeps_providing_its_agent_and_command_to_claude_code() -> TestResult {
    use domain::resource::ResourceKind;
    let fixture = PluginFixture::with_configuration(&HarnessConfiguration::new(
        true,
        [HarnessId::ClaudeCode, HarnessId::Cursor],
    ))?;
    crate::test_support::install_test_harness_stub(&fixture.home, ".cursor")?;
    let files = [
        DESIGN_FILES[0],
        DESIGN_FILES[1],
        DESIGN_AGENT,
        DESIGN_COMMAND,
    ];
    fixture.install_official_plugin(&files)?;
    fixture.observe();
    // Only a settings change, so the next observation reuses the plugin folder's members.
    PluginFixture::write(
        &fixture.home.join(".claude/settings.json"),
        r#"{"enabledPlugins": {"frontend-design@claude-plugins-official": true}, "theme": "dark"}"#,
    )?;
    fixture.observe();
    let installed = fixture.install_official_from_marketplace(&files)?;
    fixture.observe();
    for kind in [
        ResourceKind::Skill,
        ResourceKind::Agent,
        ResourceKind::Command,
    ] {
        let detail = fixture.plain_detail(&installed_of(&installed, kind)?)?;
        assert!(
            PluginFixture::claude_receipt(&detail).is_none(),
            "{kind:?}: Claude Code loads it from its plugin"
        );
    }
    let kitling = fixture.home.join(".claude/skills/kitling");
    let written = walk_files(&kitling)
        .into_iter()
        .filter(|path| {
            ["frontend-design", "design-reviewer", "ship-design"]
                .iter()
                .any(|name| path.to_string_lossy().contains(name))
        })
        .collect::<Vec<_>>();
    assert!(
        written.is_empty(),
        "no Kitling copy beside the plugin: {written:?}"
    );
    Ok(())
}

fn walk_files(folder: &Path) -> Vec<std::path::PathBuf> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .flat_map(|entry| {
            let path = entry.path();
            if path.is_dir() {
                walk_files(&path)
            } else {
                vec![path]
            }
        })
        .collect()
}

#[test]
fn a_trusted_project_turning_a_user_plugin_off_delivers_no_user_copy() -> TestResult {
    let fixture = PluginFixture::with_configuration(&HarnessConfiguration::new(
        true,
        [HarnessId::ClaudeCode, HarnessId::Codex, HarnessId::Cursor],
    ))?;
    crate::test_support::install_test_harness_stub(&fixture.home, ".cursor")?;
    fixture.install_plugin(SKILL)?;
    fixture.enable_plugin(true)?;
    fixture.observe();
    let resource_id = fixture.import(SKILL)?;
    fixture.add_project("app")?;
    PluginFixture::write(
        &fixture.root.path().join("app/.claude/settings.json"),
        r#"{"enabledPlugins":{"acme-tools@acme":false}}"#,
    )?;
    fixture.trust_project("app")?;
    fixture.observe();

    let detail = fixture.detail(&resource_id)?;
    assert!(
        !fixture.has_claude_copy(),
        "a user copy would load in every repo"
    );
    assert!(
        !fixture.home.join(".cursor/skills/release-notes").exists(),
        "Cursor loads the same plugin"
    );
    assert!(PluginFixture::claude_receipt(&detail).is_none());
    assert!(
        detail
            .installation_receipts
            .iter()
            .all(|receipt| receipt.harness != HarnessId::Cursor)
    );
    let claude_user = claude_user_target(&detail).ok_or("no Claude Code user Target")?;
    assert!(
        detail
            .plugin_provided
            .iter()
            .any(|provided| provided.target_id == claude_user && provided.plugin == "acme-tools"),
        "{:?}",
        detail.plugin_provided
    );
    Ok(())
}

#[test]
fn a_provided_targets_link_is_removed_and_the_copy_it_pointed_at_stays() -> TestResult {
    let configuration = linked_configuration();
    let fixture = PluginFixture::with_configuration(&configuration)?;
    fixture.observe();
    // A first Resource starts the Library, so a Project can be added.
    fixture.import_folder(
        "unrelated",
        "---\nname: unrelated\ndescription: Something else\n---\n\nOther.\n",
        None,
    )?;
    fixture.add_project("app")?;
    fixture.trust_project("app")?;
    let project = fixture.root.path().join("app");
    let folder = fixture
        .home
        .join(".claude/plugins/cache/acme/acme-tools/1.0.0");
    PluginFixture::write(&folder.join("skills/release-notes/SKILL.md"), SKILL)?;
    PluginFixture::write(
        &fixture.home.join(".claude/plugins/installed_plugins.json"),
        &format!(
            "{{\"version\": 2, \"plugins\": {{\"acme-tools@acme\": [{{\"scope\": \"project\", \
             \"projectPath\": {:?}, \"installPath\": {:?}}}]}}}}",
            project.canonicalize()?.display().to_string(),
            folder.display().to_string()
        ),
    )?;
    let settings = project.join(".claude/settings.json");
    PluginFixture::write(&settings, r#"{"enabledPlugins":{"acme-tools@acme":false}}"#)?;
    fixture.observe();
    // The Project's Claude Code skills folder is a link to Codex's.
    std::fs::create_dir_all(project.join(".agents/skills"))?;
    std::os::unix::fs::symlink("../.agents/skills", project.join(".claude/skills"))?;
    let resource_id = fixture.import_into(SKILL, Some(fixture.project_id("app")?))?;
    let detail = fixture.detail(&resource_id)?;
    let alias = PluginFixture::claude_receipt(&detail).ok_or("no Claude receipt")?;
    assert!(
        alias.linked_alias.is_some(),
        "Claude Code links to Codex's copy"
    );
    let codex = codex_receipt(&detail).ok_or("no Codex receipt")?;
    let codex_copy = std::path::PathBuf::from(&codex.absolute_path);
    let codex_bytes = std::fs::read(&codex_copy)?;

    PluginFixture::write(&settings, r#"{"enabledPlugins":{"acme-tools@acme":true}}"#)?;
    fixture.observe();
    let detail = fixture.detail(&resource_id)?;
    assert!(
        PluginFixture::claude_receipt(&detail).is_none(),
        "{:?}",
        detail.plugin_provided
    );
    assert!(
        std::fs::symlink_metadata(project.join(".claude/skills"))?
            .file_type()
            .is_symlink(),
        "the person's folder link stays"
    );
    assert_eq!(
        std::fs::read(&codex_copy)?,
        codex_bytes,
        "Codex's copy is unchanged"
    );
    assert!(codex_receipt(&detail).is_some());
    Ok(())
}

/// Claude Code's alias in the Project points at Codex's copy: when Codex's own plugin starts
/// giving Codex the skill there, Codex's copy stays, since removing it would break the alias.
#[test]
fn a_provided_targets_copy_a_live_alias_points_at_is_kept() -> TestResult {
    let fixture = PluginFixture::new()?;
    fixture.observe();
    fixture.import_folder(
        "unrelated",
        "---\nname: unrelated\ndescription: Something else\n---\n\nOther.\n",
        None,
    )?;
    fixture.add_project("app")?;
    fixture.trust_project("app")?;
    let project = fixture.root.path().join("app");
    PluginFixture::write(
        &fixture
            .home
            .join(".codex/plugins/cache/acme/acme-tools/1.0.0/skills/release-notes/SKILL.md"),
        SKILL,
    )?;
    let settings = project.join(".codex/config.toml");
    PluginFixture::write(
        &settings,
        "[plugins.\"acme-tools@acme\"]\nenabled = false\n",
    )?;
    std::fs::create_dir_all(project.join(".agents/skills"))?;
    std::fs::create_dir_all(project.join(".claude"))?;
    std::os::unix::fs::symlink("../.agents/skills", project.join(".claude/skills"))?;
    fixture.observe();
    let resource_id = fixture.import_into(SKILL, Some(fixture.project_id("app")?))?;
    let detail = fixture.detail(&resource_id)?;
    let alias = PluginFixture::claude_receipt(&detail).ok_or("no Claude receipt")?;
    assert!(
        alias.linked_alias.is_some(),
        "Claude Code reads Codex's copy"
    );
    let codex_copy = project.join(".agents/skills/release-notes/SKILL.md");
    let codex_bytes = std::fs::read(&codex_copy)?;

    PluginFixture::write(&settings, "[plugins.\"acme-tools@acme\"]\nenabled = true\n")?;
    fixture.observe();
    let detail = fixture.detail(&resource_id)?;
    let codex_target = detail
        .targets
        .iter()
        .find(|target| {
            target.harness == HarnessId::Codex && target.scope == domain::resource::Scope::Project
        })
        .ok_or("no Codex Project Target")?;
    assert!(
        detail.plugin_providing(codex_target.id.as_str()).is_some(),
        "{:?}",
        detail.plugin_provided
    );
    assert_eq!(
        std::fs::read(&codex_copy)?,
        codex_bytes,
        "Codex's copy stays"
    );
    assert!(codex_receipt(&detail).is_some());
    assert!(PluginFixture::claude_receipt(&detail).is_some());
    Ok(())
}

/// An edited Kitling copy at a Target a plugin now provides: the detail says so, and the
/// person keeps it or moves it to the Trash.
fn edited_copy_beside_plugin() -> TestResult<(PluginFixture, domain::identifiers::ResourceId)> {
    let configuration = HarnessConfiguration::new(true, [HarnessId::ClaudeCode]);
    let mut fixture = PluginFixture::with_configuration(&configuration)?;
    fixture.install_plugin(SKILL)?;
    fixture.enable_plugin(false)?;
    fixture.observe();
    let resource_id = fixture.import(SKILL)?;
    fixture.harness.runtime.close();
    std::fs::write(fixture.claude_copy().join("SKILL.md"), EDITED_SKILL)?;
    fixture.enable_plugin(true)?;
    fixture.restart(&configuration);
    Ok((fixture, resource_id))
}

fn edited_beside_plugin(detail: &engine::read_models::ResourceDetail) -> Option<(String, String)> {
    detail
        .taken_copies
        .iter()
        .find_map(|copy| match &copy.reason {
            engine::read_models::TakenCopyReason::EditedBesidePlugin {
                plugin,
                installation_id,
            } => Some((plugin.clone(), installation_id.clone())),
            _ => None,
        })
}

#[test]
fn an_edited_copy_beside_a_plugin_asks_and_keep_mine_leaves_its_bytes_for_good() -> TestResult {
    let (mut fixture, resource_id) = edited_copy_beside_plugin()?;
    let detail = fixture.detail(&resource_id)?;
    let (plugin, _) = edited_beside_plugin(&detail).ok_or("no line for the edited copy")?;
    assert_eq!(plugin, "acme-tools");
    let target = claude_user_target(&detail).ok_or("no target")?;

    mutate(
        &fixture.harness,
        engine::mutations::LibraryMutation::ExcludeTarget {
            resource_id: resource_id.clone(),
            target_id: target,
        },
    )?;
    let entrypoint = fixture.claude_copy().join("SKILL.md");
    assert_eq!(std::fs::read_to_string(&entrypoint)?, EDITED_SKILL);
    fixture.restart(&HarnessConfiguration::new(true, [HarnessId::ClaudeCode]));
    let detail = fixture.detail(&resource_id)?;
    assert!(
        edited_beside_plugin(&detail).is_none(),
        "the line stays hidden"
    );
    assert_eq!(std::fs::read_to_string(&entrypoint)?, EDITED_SKILL);
    Ok(())
}

#[test]
fn move_to_trash_takes_an_edited_copy_beside_a_plugin_to_the_trash() -> TestResult {
    let (fixture, resource_id) = edited_copy_beside_plugin()?;
    let detail = fixture.detail(&resource_id)?;
    let (_, installation_id) = edited_beside_plugin(&detail).ok_or("no line")?;
    let removal = deletion_plan(&fixture, &detail)?
        .changed_copy_trash(&installation_id)
        .ok_or("no Trash move for the edited copy")?;
    mutate(
        &fixture.harness,
        engine::mutations::LibraryMutation::RemoveAvailability {
            plan: Box::new(removal),
        },
    )?;
    assert!(!fixture.has_claude_copy());
    let trashed = std::fs::read_dir(fixture.home.join(".Trash"))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect::<Vec<_>>();
    assert_eq!(trashed.len(), 1, "{trashed:?}");
    assert_eq!(
        std::fs::read_to_string(trashed[0].join("SKILL.md"))?,
        EDITED_SKILL
    );
    let detail = fixture.detail(&resource_id)?;
    assert!(PluginFixture::claude_receipt(&detail).is_none());
    assert!(edited_beside_plugin(&detail).is_none());
    Ok(())
}

#[test]
fn a_copy_edited_again_after_move_to_trash_was_prepared_stays() -> TestResult {
    let (fixture, resource_id) = edited_copy_beside_plugin()?;
    let detail = fixture.detail(&resource_id)?;
    let (_, installation_id) = edited_beside_plugin(&detail).ok_or("no line")?;
    let removal = deletion_plan(&fixture, &detail)?
        .changed_copy_trash(&installation_id)
        .ok_or("no Trash move for the edited copy")?;
    let entrypoint = fixture.claude_copy().join("SKILL.md");
    let again = EDITED_SKILL.replace("# My edit", "# My second edit");
    std::fs::write(&entrypoint, &again)?;
    let refused = mutate(
        &fixture.harness,
        engine::mutations::LibraryMutation::RemoveAvailability {
            plan: Box::new(removal),
        },
    )
    .err()
    .map_or_default(|error| error.to_string());
    assert!(
        refused.contains("availability changed after removal was prepared"),
        "{refused}"
    );
    assert_eq!(std::fs::read_to_string(&entrypoint)?, again);
    assert!(
        !fixture.home.join(".Trash").exists()
            || std::fs::read_dir(fixture.home.join(".Trash"))?
                .next()
                .is_none()
    );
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
fn an_unedited_copy_at_a_target_that_becomes_provided_is_removed_with_its_receipt() -> TestResult {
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
    assert!(
        !fixture.has_claude_copy(),
        "Claude Code would load the skill twice"
    );
    let detail = fixture.detail(&resource_id)?;
    let target = claude_user_target(&detail).ok_or("no target")?;
    assert!(detail.plugin_providing(&target).is_some());
    assert!(PluginFixture::claude_receipt(&detail).is_none());

    fixture.add_project("later")?;
    assert!(
        !fixture.has_claude_copy(),
        "not delivered again while the plugin provides it"
    );
    Ok(())
}
#[test]
fn the_cleanup_beside_a_plugin_is_told_once_until_dismissed() -> TestResult {
    let fixture = PluginFixture::with_configuration(&HarnessConfiguration::new(
        true,
        [HarnessId::ClaudeCode],
    ))?;
    fixture.install_plugin(SKILL)?;
    fixture.enable_plugin(false)?;
    fixture.observe();
    fixture.import(SKILL)?;
    assert_eq!(
        fixture.plugin_duplicate_cleanup()?,
        Some(engine::read_models::PluginDuplicateCleanup::default()),
        "nothing removed yet"
    );

    fixture.enable_plugin(true)?;
    fixture.observe();
    assert!(!fixture.has_claude_copy());
    assert_eq!(
        fixture.plugin_duplicate_cleanup()?,
        Some(engine::read_models::PluginDuplicateCleanup {
            removed: 1,
            kept: Vec::new(),
        })
    );

    let dismissed =
        fixture
            .harness
            .runtime
            .execute(LibraryCommand::DismissPluginDuplicateCleanup {
                generation: fixture.harness.coordinator().current_generation()?,
            });
    assert!(matches!(
        dismissed,
        Ok(CommandResult::PluginDuplicateCleanupDismissed {})
    ));
    assert_eq!(fixture.plugin_duplicate_cleanup()?, None);
    // A later cleanup never brings the notice back.
    fixture.enable_plugin(false)?;
    fixture.observe();
    assert!(fixture.has_claude_copy());
    fixture.enable_plugin(true)?;
    fixture.observe();
    assert!(!fixture.has_claude_copy());
    assert_eq!(fixture.plugin_duplicate_cleanup()?, None);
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
    assert!(!fixture.has_claude_copy(), "the unedited duplicate left");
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
        home.join(".claude/skills/instant-skill/SKILL.md"),
        home.join(".agents/skills/instant-skill/SKILL.md"),
    ];
    assert!(copies.iter().all(|copy| !copy.exists()));

    harness.runtime.request_plugin_observation();
    harness.runtime.run_until_idle();
    assert!(
        copies.iter().all(|copy| copy.exists()),
        "the observation finds no plugin and reconciles what waited"
    );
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

    fixture.observe();
    assert!(
        fixture.has_claude_copy(),
        "the retry finds nothing new to read, yet reconciles the change"
    );
    Ok(())
}

#[test]
fn a_modified_copy_at_a_provided_target_is_not_removable_and_stays_visible() -> TestResult {
    let configuration = HarnessConfiguration::new(true, [HarnessId::ClaudeCode]);
    let mut fixture = PluginFixture::with_configuration(&configuration)?;
    fixture.install_plugin(SKILL)?;
    fixture.enable_plugin(false)?;
    fixture.observe();
    let resource_id = fixture.import(SKILL)?;
    fixture.harness.runtime.close();
    std::fs::write(fixture.claude_copy().join("SKILL.md"), EDITED_SKILL)?;
    fixture.enable_plugin(true)?;
    fixture.restart(&configuration);
    let target = claude_user_target(&fixture.detail(&resource_id)?).ok_or("no target")?;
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
        home.join(".claude/skills/instant-skill/SKILL.md"),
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
        !fixture.has_claude_copy(),
        "the unedited duplicate leaves once the plugin counts"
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

    let runtime = &fixture.harness.runtime;
    runtime.request_plugin_observation();
    let lane = crate::scheduling::LibraryExecutionClass::Maintenance;
    let work = scheduler
        .take_next_scheduled(lane)
        .ok_or("no observation")?;
    let ExecutionOutcome::Maintenance(outcome) = runtime.execute_scheduled(lane, work, false)
    else {
        return Err("not a maintenance outcome".into());
    };
    assert!(runtime.plugins_observed());
    assert!(
        settle_maintenance(scheduler, outcome, HostStay::WhileOpen).lists_changed,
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
    let _second_dispatcher = crate::test_support::keep_callsite_interest_per_thread();
    let names = Names::default();
    tracing::subscriber::with_default(tracing_subscriber::registry().with(names.clone()), run);
    names.0.lock().map_or_default(|names| names.clone())
}

/// A deletion plan inspects every copy and native source of the Resource.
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
        !fixture.has_claude_copy(),
        "the duplicate left once, through a plan"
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
    plain.ok_or("no read")??;
    Ok(())
}

#[test]
fn an_edited_copy_at_a_provided_target_stays_until_it_is_reverted() -> TestResult {
    let configuration = HarnessConfiguration::new(true, [HarnessId::ClaudeCode]);
    let mut fixture = PluginFixture::with_configuration(&configuration)?;
    fixture.install_plugin(SKILL)?;
    fixture.enable_plugin(false)?;
    fixture.observe();
    let resource_id = fixture.import(SKILL)?;
    let entrypoint = fixture.claude_copy().join("SKILL.md");
    let original = std::fs::read(&entrypoint)?;
    // While Kitling is closed, the plugin is turned on and Kitling's copy edited.
    fixture.harness.runtime.close();
    std::fs::write(&entrypoint, EDITED_SKILL)?;
    fixture.enable_plugin(true)?;
    fixture.restart(&configuration);
    let detail = fixture.detail(&resource_id)?;
    let target = claude_user_target(&detail).ok_or("no target")?;
    assert!(detail.plugin_providing(&target).is_some());
    let receipt = PluginFixture::claude_receipt(&detail).ok_or("no Claude receipt")?;
    assert_eq!(
        receipt.status,
        domain::installation::InstallationStatus::Modified
    );
    assert!(detail.removable_copy(&target).is_none());
    assert_eq!(std::fs::read_to_string(&entrypoint)?, EDITED_SKILL);
    assert!(
        fixture
            .harness
            .scheduler()
            .enqueue_all_harness_reconciliation()
    );
    fixture.harness.runtime.run_until_idle();
    assert_eq!(std::fs::read_to_string(&entrypoint)?, EDITED_SKILL);
    assert_eq!(
        fixture.plugin_duplicate_cleanup()?,
        Some(engine::read_models::PluginDuplicateCleanup {
            removed: 0,
            kept: vec![resource_id.clone()],
        }),
        "the cleanup notice counts the edited copy it kept"
    );

    std::fs::write(&entrypoint, &original)?;
    fixture.observe();
    // The next reconciliation (a Library change, a plugin change, or the next start) removes it.
    assert!(
        fixture
            .harness
            .scheduler()
            .enqueue_all_harness_reconciliation()
    );
    fixture.harness.runtime.run_until_idle();
    assert!(
        !fixture.has_claude_copy(),
        "the reverted copy is unedited again"
    );
    let detail = fixture.detail(&resource_id)?;
    assert!(PluginFixture::claude_receipt(&detail).is_none());
    assert_eq!(
        fixture.plugin_duplicate_cleanup()?,
        Some(engine::read_models::PluginDuplicateCleanup {
            removed: 1,
            kept: Vec::new(),
        })
    );
    Ok(())
}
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

#[test]
fn plugin_provided_target_is_left_alone_by_automatic_sync() -> TestResult {
    let fixture = PluginFixture::new()?;
    fixture.install_plugin(SKILL)?;
    fixture.enable_plugin(true)?;
    fixture.observe();
    let resource_id = fixture.import(SKILL)?;
    fixture.observe();

    let kitling_copy = fixture.home.join(".claude/skills/release-notes/SKILL.md");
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
