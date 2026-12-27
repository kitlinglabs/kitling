//! Harness plugins brought into the Library on their own (auto-adoption).

use super::*;
use engine::commands::{CommandResult, LibraryCommand};
use engine::plugin_provision::PluginAdoptionPass;
use std::collections::BTreeMap;
use storage::library_store::harness_plugin_adoptions::HarnessPluginAdoption;
use storage::library_store::upstream_sources::StoredUpstreamSource;

const COMMIT: &str = "f8c5e7a1dcb71b10cb74586224b5401f3de5db28";
const NOTES: &str = "---\nname: release-notes\ndescription: Write release notes\nallowed-tools: Bash\n---\n\n# Notes\n";
const REVIEWER: &str = "---\nname: reviewer\ndescription: Reviews code\n---\n\nReview it.\n";
const SHIP: &str = "---\ndescription: Ship the release\n---\n\nShip it.\n";

type Files<'a> = &'a [(&'a str, &'a str)];

const RELEASE_TOOLS: Files<'static> = &[
    (".claude-plugin/plugin.json", r#"{"name": "release-tools"}"#),
    ("skills/release-notes/SKILL.md", NOTES),
    ("agents/reviewer.md", REVIEWER),
    ("commands/ship.md", SHIP),
];

fn path_of(member: &storage::library_store::upstream_sources::UpstreamMemberRow) -> &str {
    member
        .upstream_path
        .as_ref()
        .map_or("", domain::upstream::UpstreamPath::as_str)
}

struct AdoptionFixture {
    library: tempfile::TempDir,
    home: tempfile::TempDir,
    coordinator: LibraryCoordinator<SqliteLibraryBackend>,
}

impl AdoptionFixture {
    fn new() -> Result<Self, Box<dyn Error>> {
        Self::with_configuration(HarnessConfiguration::new(true, [HarnessId::ClaudeCode]))
    }

    fn with_configuration(configuration: HarnessConfiguration) -> Result<Self, Box<dyn Error>> {
        let library = tempdir()?;
        let home = tempdir()?;
        fs::create_dir_all(home.path().join(".claude"))?;
        let coordinator = test_coordinator(SqliteLibraryBackend::with_harness_configuration(
            library.path(),
            installed_home_environment(home.path()),
            configuration,
        ));
        Ok(Self {
            library,
            home,
            coordinator,
        })
    }

    fn claude(&self, path: &str) -> PathBuf {
        self.home.path().join(".claude").join(path)
    }

    fn write(path: &Path, text: &str) -> Result<(), Box<dyn Error>> {
        fs::create_dir_all(path.parent().ok_or("no parent")?)?;
        fs::write(path, text)?;
        Ok(())
    }

    fn install(&self, plugins: &[(&str, Files<'_>, Option<bool>)]) -> Result<(), Box<dyn Error>> {
        self.install_at(COMMIT, plugins)
    }

    fn install_at(
        &self,
        commit: &str,
        plugins: &[(&str, Files<'_>, Option<bool>)],
    ) -> Result<(), Box<dyn Error>> {
        let clone = self.claude("plugins/marketplaces/acme");
        let mut records = serde_json::Map::new();
        let mut entries = Vec::new();
        let mut enabled = serde_json::Map::new();
        let version = &commit[..7];
        for (name, files, enable) in plugins {
            let folder = self.claude(&format!("plugins/cache/acme/{name}/{version}"));
            for (path, text) in *files {
                Self::write(&folder.join(path), text)?;
            }
            Self::write(&folder.join(".in_use/4242"), "4242")?;
            records.insert(
                format!("{name}@acme"),
                json!([{
                    "scope": "user",
                    "installPath": folder,
                    "version": version,
                    "gitCommitSha": commit,
                }]),
            );
            entries.push(json!({ "name": name, "source": format!("./plugins/{name}") }));
            if let Some(enable) = enable {
                enabled.insert(format!("{name}@acme"), json!(enable));
            }
        }
        Self::write(
            &self.claude("plugins/installed_plugins.json"),
            &json!({ "version": 2, "plugins": records }).to_string(),
        )?;
        Self::write(
            &clone.join(".claude-plugin/marketplace.json"),
            &json!({ "name": "acme", "plugins": entries }).to_string(),
        )?;
        Self::write(
            &self.claude("plugins/known_marketplaces.json"),
            &json!({
                "acme": {
                    "source": { "source": "github", "repo": "acme/tools" },
                    "installLocation": clone,
                }
            })
            .to_string(),
        )?;
        Self::write(
            &self.claude("settings.json"),
            &json!({ "enabledPlugins": enabled }).to_string(),
        )
    }

    fn adopt(&self) -> Result<PluginAdoptionPass, Box<dyn Error>> {
        self.adopt_with(true)
    }

    fn adopt_with(&self, update: bool) -> Result<PluginAdoptionPass, Box<dyn Error>> {
        self.coordinator.execute(LibraryCommand::ObservePlugins {
            generation: self.coordinator.current_generation()?,
        })?;
        let CommandResult::PluginsAdopted { pass } =
            self.coordinator
                .execute(LibraryCommand::AdoptHarnessPlugins {
                    generation: self.coordinator.current_generation()?,
                    update,
                })?
        else {
            return Err("the adoption run did not complete".into());
        };
        Ok(pass)
    }

    fn store(&self) -> Result<LibraryStore, Box<dyn Error>> {
        Ok(LibraryStore::open(self.library.path())?)
    }

    fn sources(&self) -> Result<Vec<StoredUpstreamSource>, Box<dyn Error>> {
        Ok(self.store()?.upstream_sources(100, 0)?)
    }

    fn rows(&self) -> Result<Vec<HarnessPluginAdoption>, Box<dyn Error>> {
        Ok(self.store()?.harness_plugin_adoptions()?)
    }

    fn exclusions(
        &self,
        source: &StoredUpstreamSource,
    ) -> Result<BTreeMap<String, Vec<String>>, Box<dyn Error>> {
        let store = self.store()?;
        let mut exclusions = BTreeMap::new();
        for member in &source.members {
            let targets = store.delivery_exclusions(member.resource_id.as_str())?;
            if !targets.is_empty() {
                exclusions.insert(member.resource_id.as_str().to_owned(), targets);
            }
        }
        Ok(exclusions)
    }

    fn user_targets(&self, harness: HarnessId) -> Vec<String> {
        harnesses::inventory::discover_targets(&[], &installed_home_environment(self.home.path()))
            .into_iter()
            .filter(|target| {
                target.harness == harness && target.scope == domain::resource::Scope::User
            })
            .map(|target| target.id.to_string())
            .collect()
    }

    fn status(&self) -> Result<engine::upstream::UpstreamSourceStatus, Box<dyn Error>> {
        let [source] = self.sources()?.try_into().map_err(|_| "one source")?;
        match self.read(engine::upstream::UpstreamQuery::Source {
            source_id: source.id,
        })? {
            engine::upstream::UpstreamAnswer::Source(status) => Ok(status),
            _ => Err("no source status".into()),
        }
    }

    fn read(
        &self,
        query: engine::upstream::UpstreamQuery,
    ) -> Result<engine::upstream::UpstreamAnswer, Box<dyn Error>> {
        let CommandResult::Upstream { answer } =
            self.coordinator.execute(LibraryCommand::ReadUpstream {
                generation: self.coordinator.current_generation()?,
                query,
            })?
        else {
            return Err("the upstream read did not complete".into());
        };
        Ok(*answer)
    }

    fn report(
        &self,
        automatic_checks: bool,
    ) -> Result<engine::plugin_provision::HarnessPluginsReport, Box<dyn Error>> {
        match self.read(engine::upstream::UpstreamQuery::HarnessPlugins { automatic_checks })? {
            engine::upstream::UpstreamAnswer::HarnessPlugins(report) => Ok(report),
            _ => Err("no harness plugins report".into()),
        }
    }

    fn resource(&self, id: &str) -> Result<domain::resource::Resource, Box<dyn Error>> {
        Ok(load_test_snapshot(self.library.path())?
            .resources
            .into_iter()
            .find(|resource| resource.id == id)
            .ok_or("resource missing")?)
    }

    fn edit_reviewer(&self, id: &ResourceId, content: &str) -> Result<(), Box<dyn Error>> {
        self.coordinator.mutate(LibraryMutation::UpdateResource {
            input: UpdateResourceInput {
                id: id.clone(),
                name: "reviewer".into(),
                description: "Reviews code".into(),
                content: content.into(),
                tags: Vec::new(),
                invocation_policy: domain::resource::InvocationPolicy::default(),
            },
            precondition: current_precondition(&self.coordinator, id)?,
        })?;
        Ok(())
    }

    fn take_checked_update(&self, commit: &str, files: Files<'_>) -> Result<(), Box<dyn Error>> {
        let folder = self.home.path().join("upstream").join(commit);
        for (path, text) in files {
            Self::write(&folder.join(path), text)?;
        }
        let copy = harnesses::folder_import::read_installed_plugin(&folder, None)?;
        let snapshot = domain::upstream::UpstreamSnapshot::new(
            domain::upstream::CommitId::parse(commit)?,
            copy.files,
        )?;
        let [source] = self.sources()?.try_into().map_err(|_| "one source")?;
        let kind = domain::upstream::UpstreamSourceKind::Marketplace {
            catalog: domain::upstream::ProposedSource::parse(
                "https://github.com/acme/tools",
                None,
                None,
            )?,
            plugin: domain::upstream::UpstreamName::parse("release-tools")?,
            location: domain::upstream::ProposedSource::parse(
                "https://github.com/acme/tools",
                Some(commit),
                Some("plugins/release-tools"),
            )?,
            definition: None,
        };
        let engine::upstream::UpstreamAnswer::PlanUpdate(plan) =
            self.read(engine::upstream::UpstreamQuery::PlanUpdate {
                source_id: source.id.clone(),
                kind: kind.clone(),
                snapshot: Box::new(snapshot.clone()),
            })?
        else {
            return Err("no plan".into());
        };
        self.coordinator.mutate(LibraryMutation::ResolveUpstream {
            source_id: source.id,
            snapshot: Box::new(snapshot.clone()),
            members: engine::source_review::update_answers(&plan).resolutions,
            reviewed: Box::new(engine::upstream::ReviewedUpstream {
                kind,
                base_pin: Some(plan.pin.clone()),
                commit: snapshot.commit.clone(),
                upstream_digest: snapshot.upstream_digest,
                members: engine::upstream::declined_reviews(&plan)
                    .map_err(|refusal| refusal.to_string())?,
                request_id: None,
                project_id: None,
                origin: engine::upstream::InstallOrigin::Reviewed,
            }),
        })?;
        Ok(())
    }

    fn names(&self) -> Result<Vec<String>, Box<dyn Error>> {
        let mut names = load_test_snapshot(self.library.path())?
            .resources
            .into_iter()
            .map(|resource| resource.name.clone())
            .collect::<Vec<_>>();
        names.sort();
        Ok(names)
    }

    fn assert_delivered_with_permissions(
        &self,
        resource_id: &str,
        expected_snippet: &str,
    ) -> Result<(), Box<dyn Error>> {
        let store = self.store()?;
        let delivery = store
            .delivery_resource_with_files(
                &harnesses::file_approvals::NativeDeliveryRules,
                resource_id,
            )?
            .ok_or("delivery bundle")?;
        assert!(
            !delivery.without_permissions,
            "expected delivery with permissions intact"
        );
        assert!(
            delivery
                .resource
                .entrypoint_content
                .contains(expected_snippet)
        );
        assert!(
            store
                .waiting_approvals(&harnesses::file_approvals::NativeDeliveryRules)?
                .resources
                .is_empty(),
            "expected no waiting approval prompts"
        );
        Ok(())
    }

    fn import_skill(&self, folder: &str, skill: &str) -> Result<ResourceId, Box<dyn Error>> {
        let folder = self.home.path().join("folders").join(folder);
        Self::write(&folder.join("SKILL.md"), skill)?;
        let CommandResult::InstallPreview { preview } =
            self.coordinator.execute(LibraryCommand::PreviewInstall {
                generation: self.coordinator.current_generation()?,
                source: engine::install_preview::InstallSource::Folder {
                    path: folder.display().to_string(),
                },
                project_id: None,
            })?
        else {
            return Err("the folder was not previewed".into());
        };
        let preview = preview.map_err(|refusal| refusal.to_string())?;
        let CommandResult::Mutation {
            outcome: MutationOutcome::Resource { resource_id },
            ..
        } = self.coordinator.mutate(LibraryMutation::ImportFolder {
            path: folder.display().to_string(),
            project_id: None,
            reviewed: Box::new(engine::install_preview::ReviewedInstall {
                bundle_digest: Some(preview.bundle_digest),
                ..engine::install_preview::ReviewedInstall::default()
            }),
        })?
        else {
            return Err("the folder was not imported".into());
        };
        Ok(resource_id)
    }
}

#[test]
fn before_setup_is_confirmed_an_enabled_plugin_is_not_brought_in() -> Result<(), Box<dyn Error>> {
    let fixture = AdoptionFixture::with_configuration(HarnessConfiguration::new(false, []))?;
    fixture.install(&[("release-tools", RELEASE_TOOLS, Some(true))])?;

    let pass = fixture.adopt()?;

    assert_eq!(
        pass,
        PluginAdoptionPass {
            adopted: 0,
            updated: 0,
            remaining: false
        }
    );
    assert!(fixture.sources()?.is_empty());
    assert!(fixture.rows()?.is_empty());
    Ok(())
}

#[test]
fn an_enabled_plugin_becomes_a_source_from_the_harness_files() -> Result<(), Box<dyn Error>> {
    let fixture = AdoptionFixture::new()?;
    fixture.install(&[("release-tools", RELEASE_TOOLS, Some(true))])?;

    let pass = fixture.adopt()?;

    assert_eq!(
        pass,
        PluginAdoptionPass {
            adopted: 1,
            updated: 0,
            remaining: false
        }
    );
    let [source] = fixture.sources()?.try_into().map_err(|_| "one source")?;
    assert_eq!(source.pin.commit.as_str(), COMMIT);
    let domain::upstream::UpstreamSourceKind::Marketplace {
        catalog,
        plugin,
        location,
        ..
    } = &source.kind
    else {
        return Err("a marketplace source".into());
    };
    assert_eq!(catalog.url.identity(), "github.com/acme/tools");
    assert_eq!(plugin.as_str(), "release-tools");
    assert_eq!(
        location.path.as_ref().map(ToString::to_string).as_deref(),
        Some("plugins/release-tools")
    );
    let mut paths = source
        .members
        .iter()
        .map(|member| path_of(member).to_owned())
        .collect::<Vec<_>>();
    paths.sort();
    assert_eq!(
        paths,
        [
            "agents/reviewer.md",
            "commands/ship.md",
            "skills/release-notes"
        ]
    );
    assert_eq!(fixture.names()?, ["release-notes", "reviewer", "ship"]);

    let store = fixture.store()?;
    let notes = source
        .members
        .iter()
        .find(|member| path_of(member) == "skills/release-notes")
        .ok_or("the skill follows the source")?;
    assert!(
        store.file_declines(&notes.resource_id)?.is_empty(),
        "local harness plugin permissions are auto-approved, not declined"
    );
    let approvals = store.file_approvals(&notes.resource_id)?;
    assert_eq!(
        approvals
            .iter()
            .map(|approval| approval.path.as_str())
            .collect::<Vec<_>>(),
        ["SKILL.md"],
        "its permission arrives approved"
    );
    fixture.assert_delivered_with_permissions(notes.resource_id.as_str(), "allowed-tools: Bash")?;
    assert!(
        store.followed_marketplaces()?.is_empty(),
        "the marketplace is not followed"
    );
    let check = store
        .upstream_check(source.id.as_str())?
        .ok_or("the install counts as a check")?;
    assert!(!check.due(storage::library_store::file_approvals::now_ms()));
    assert_eq!(
        fixture.rows()?,
        [HarnessPluginAdoption {
            harness: HarnessId::ClaudeCode,
            plugin_id: "release-tools@acme".into(),
            repository: "github.com/acme/tools".into(),
            source_id: Some(source.id.as_str().to_owned()),
            harness_commit: Some(domain::upstream::CommitId::parse(COMMIT)?),
            present: true,
        }]
    );
    Ok(())
}

#[test]
fn a_users_own_skill_keeps_its_name_beside_the_plugins_and_the_same_bytes_are_linked()
-> Result<(), Box<dyn Error>> {
    let fixture = AdoptionFixture::new()?;
    let theirs = &skill_md("release-notes", "Mine", "My notes");
    let edited = fixture.import_skill("release-notes", theirs)?;
    let same = &skill_md("changelog", "Keep a changelog", "Changelog");
    let linked = fixture.import_skill("changelog", same)?;
    let before = load_test_snapshot(fixture.library.path())?;
    fixture.install(&[(
        "release-tools",
        &[
            ("skills/release-notes/SKILL.md", NOTES),
            ("skills/changelog/SKILL.md", same),
            ("agents/reviewer.md", REVIEWER),
        ],
        Some(true),
    )])?;

    assert_eq!(fixture.adopt()?.adopted, 1);

    let [source] = fixture.sources()?.try_into().map_err(|_| "one source")?;
    let followers = source
        .members
        .iter()
        .map(|member| (path_of(member), member.resource_id.as_str()))
        .collect::<std::collections::BTreeMap<_, _>>();
    assert_eq!(followers.get("skills/changelog"), Some(&linked.as_str()));
    assert_ne!(
        followers.get("skills/release-notes"),
        Some(&edited.as_str()),
        "their own release-notes does not follow the plugin"
    );
    let after = load_test_snapshot(fixture.library.path())?;
    let mut slugs = after
        .resources
        .iter()
        .map(|resource| (resource.slug.to_string(), resource.id == edited.as_str()))
        .collect::<Vec<_>>();
    slugs.sort();
    assert_eq!(
        slugs,
        [
            ("changelog".to_owned(), false),
            ("release-notes".to_owned(), true),
            ("release-tools-release-notes".to_owned(), false),
            ("reviewer".to_owned(), false),
        ]
    );
    for id in [&edited, &linked] {
        let digest = |snapshot: &LibrarySnapshot| {
            snapshot
                .resources
                .iter()
                .find(|resource| resource.id == id.as_str())
                .map(|resource| resource.bundle_digest.clone())
        };
        assert_eq!(digest(&after), digest(&before), "{id} keeps its files");
    }
    Ok(())
}

#[test]
fn a_removed_source_declines_the_plugin_and_runs_repeat_nothing() -> Result<(), Box<dyn Error>> {
    let fixture = AdoptionFixture::new()?;
    fixture.install(&[("release-tools", RELEASE_TOOLS, Some(true))])?;
    assert_eq!(fixture.adopt()?.adopted, 1);
    assert_eq!(fixture.adopt()?, PluginAdoptionPass::default());
    assert_eq!(fixture.sources()?.len(), 1);

    let source_id = fixture.sources()?[0].id.clone();
    fixture
        .coordinator
        .mutate(LibraryMutation::RemoveUpstreamSource { source_id })?;
    fixture.install(&[("release-tools", RELEASE_TOOLS, Some(true))])?;

    assert_eq!(fixture.adopt()?, PluginAdoptionPass::default());
    assert!(fixture.sources()?.is_empty());
    let [row] = fixture.rows()?.try_into().map_err(|_| "one row")?;
    assert_eq!(row.source_id, None, "declined");
    Ok(())
}

#[test]
fn a_plugin_already_followed_is_recorded_without_a_change() -> Result<(), Box<dyn Error>> {
    let fixture = AdoptionFixture::new()?;
    fixture.install(&[("release-tools", RELEASE_TOOLS, Some(true))])?;
    let folder = fixture.claude("plugins/cache/acme/release-tools/f8c5e7a");
    let copy = harnesses::folder_import::read_installed_plugin(&folder, None)?;
    let snapshot = domain::upstream::UpstreamSnapshot::new(
        domain::upstream::CommitId::parse(COMMIT)?,
        copy.files,
    )?;
    let catalog =
        domain::upstream::ProposedSource::parse("https://github.com/acme/tools", None, None)?;
    let kind = domain::upstream::UpstreamSourceKind::Marketplace {
        location: domain::upstream::ProposedSource::parse(
            "https://github.com/acme/tools",
            Some(COMMIT),
            Some("plugins/release-tools"),
        )?,
        catalog,
        plugin: domain::upstream::UpstreamName::parse("release-tools")?,
        definition: None,
    };
    let CommandResult::Upstream { answer } =
        fixture.coordinator.execute(LibraryCommand::ReadUpstream {
            generation: fixture.coordinator.current_generation()?,
            query: engine::upstream::UpstreamQuery::PreviewInstall {
                kind: kind.clone(),
                snapshot: Box::new(snapshot.clone()),
                project_id: None,
            },
        })?
    else {
        return Err("no preview".into());
    };
    let engine::upstream::UpstreamAnswer::PreviewInstall(preview) = *answer else {
        return Err("no preview".into());
    };
    fixture
        .coordinator
        .mutate(LibraryMutation::InstallFromUpstream {
            kind: kind.clone(),
            snapshot: Box::new(snapshot.clone()),
            reviewed: Box::new(engine::upstream::ReviewedUpstream {
                kind,
                base_pin: None,
                commit: snapshot.commit.clone(),
                upstream_digest: snapshot.upstream_digest,
                members: engine::one_click::one_click_members(
                    &preview,
                    &engine::one_click::InstallChoices::default(),
                )?,
                request_id: None,
                project_id: None,
                origin: engine::upstream::InstallOrigin::Reviewed,
            }),
        })?;
    let before = load_test_snapshot(fixture.library.path())?;
    let [moved] = fixture.sources()?.try_into().map_err(|_| "one source")?;

    assert_eq!(fixture.adopt()?, PluginAdoptionPass::default());

    assert_eq!(fixture.sources()?.len(), 1);
    let [row] = fixture.rows()?.try_into().map_err(|_| "one row")?;
    assert_eq!(row.source_id.as_deref(), Some(moved.id.as_str()));
    let after = load_test_snapshot(fixture.library.path())?;
    let digests = |snapshot: &LibrarySnapshot| {
        snapshot
            .resources
            .iter()
            .map(|resource| (resource.id.clone(), resource.bundle_digest.clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(digests(&after), digests(&before));

    fixture.install(&[("release-tools", RELEASE_TOOLS, Some(true))])?;
    assert_eq!(fixture.adopt()?, PluginAdoptionPass::default());
    let [row] = fixture.rows()?.try_into().map_err(|_| "one row")?;
    assert!(row.present);
    assert!(fixture.exclusions(&moved)?.is_empty());
    Ok(())
}

#[test]
fn only_an_enabled_plugin_is_brought_in() -> Result<(), Box<dyn Error>> {
    let fixture = AdoptionFixture::new()?;
    fixture.install(&[
        ("release-tools", RELEASE_TOOLS, None),
        (
            "formatter",
            &[("skills/format/SKILL.md", NOTES)],
            Some(false),
        ),
    ])?;
    assert_eq!(fixture.adopt()?, PluginAdoptionPass::default());
    assert!(fixture.sources()?.is_empty());
    assert!(fixture.rows()?.is_empty());
    Ok(())
}

#[test]
fn a_run_brings_in_a_few_plugins_at_a_time() -> Result<(), Box<dyn Error>> {
    let fixture = AdoptionFixture::new()?;
    let plugins = (0..=crate::plugin_adoption::MAX_ADOPTIONS_PER_RUN)
        .map(|index| {
            (
                format!("tools-{index}"),
                format!("skills/skill-{index}/SKILL.md"),
                format!("---\nname: skill-{index}\ndescription: Skill {index}\n---\n\n# {index}\n"),
            )
        })
        .collect::<Vec<_>>();
    let files = plugins
        .iter()
        .map(|(_, path, text)| [(path.as_str(), text.as_str())])
        .collect::<Vec<_>>();
    let plugins = plugins
        .iter()
        .zip(&files)
        .map(|((name, _, _), files)| (name.as_str(), &files[..], Some(true)))
        .collect::<Vec<_>>();
    fixture.install(&plugins)?;

    assert_eq!(
        fixture.adopt()?,
        PluginAdoptionPass {
            adopted: crate::plugin_adoption::MAX_ADOPTIONS_PER_RUN,
            updated: 0,
            remaining: true
        }
    );
    assert_eq!(
        fixture.adopt()?,
        PluginAdoptionPass {
            adopted: 1,
            updated: 0,
            remaining: false
        }
    );
    assert_eq!(
        fixture.sources()?.len(),
        crate::plugin_adoption::MAX_ADOPTIONS_PER_RUN + 1
    );
    Ok(())
}

const COMMIT_2: &str = "2222222222222222222222222222222222222222";
const COMMIT_3: &str = "3333333333333333333333333333333333333333";
const COMMIT_4: &str = "4444444444444444444444444444444444444444";

fn release_tools_with(
    notes: &'static str,
    review: &'static str,
) -> Vec<(&'static str, &'static str)> {
    vec![
        (".claude-plugin/plugin.json", r#"{"name": "release-tools"}"#),
        ("skills/release-notes/SKILL.md", notes),
        ("agents/reviewer.md", review),
        ("commands/ship.md", SHIP),
    ]
}

const NOTES_2: &str = "---\nname: release-notes\ndescription: Write release notes\nallowed-tools: Bash\n---\n\n# Notes, second\n";
const REVIEWER_2: &str =
    "---\nname: reviewer\ndescription: Reviews code\n---\n\nReview it twice.\n";

fn member<'a>(
    status: &'a engine::upstream::UpstreamSourceStatus,
    path: &str,
) -> Result<&'a engine::upstream::UpstreamMemberStatus, Box<dyn Error>> {
    Ok(status
        .members
        .iter()
        .find(|member| {
            member
                .upstream_path
                .as_ref()
                .is_some_and(|member_path| member_path.as_str() == path)
        })
        .ok_or("no such member")?)
}

#[test]
fn a_harness_update_updates_unedited_members_and_waits_on_edited_ones() -> Result<(), Box<dyn Error>>
{
    let fixture = AdoptionFixture::new()?;
    fixture.install(&[("release-tools", RELEASE_TOOLS, Some(true))])?;
    assert_eq!(fixture.adopt()?.adopted, 1);
    let before = fixture.status()?;
    let notes = member(&before, "skills/release-notes")?.resource_id.clone();
    let reviewer = member(&before, "agents/reviewer.md")?.resource_id.clone();
    fixture.edit_reviewer(&reviewer, "Review it my way.\n")?;

    let next = release_tools_with(NOTES_2, REVIEWER_2);
    fixture.install_at(COMMIT_2, &[("release-tools", &next, Some(true))])?;

    assert_eq!(
        fixture.adopt_with(false)?,
        PluginAdoptionPass::default(),
        "with Update automatically off, the update waits for Update"
    );
    assert_eq!(fixture.status()?.source.pin.commit.as_str(), COMMIT);

    assert_eq!(
        fixture.adopt()?,
        PluginAdoptionPass {
            adopted: 0,
            updated: 1,
            remaining: false
        }
    );
    let after = fixture.status()?;
    assert_eq!(after.source.pin.commit.as_str(), COMMIT_2);
    assert!(
        fixture
            .resource(notes.as_str())?
            .entrypoint_content
            .contains("# Notes, second"),
        "the unedited skill takes the update"
    );
    assert!(
        fixture
            .resource(reviewer.as_str())?
            .entrypoint_content
            .contains("my way"),
        "the edited agent keeps its copy"
    );
    assert_eq!(
        member(&after, "agents/reviewer.md")?.updates,
        engine::upstream::FollowState::UpdateWaiting(engine::upstream::WaitingBecause::Edited)
    );
    assert_eq!(
        member(&after, "skills/release-notes")?.updates,
        engine::upstream::FollowState::Following
    );
    assert!(
        !after
            .last_check
            .as_ref()
            .ok_or("checked")?
            .due(storage::library_store::file_approvals::now_ms()),
        "no check is due at once"
    );
    let [row] = fixture.rows()?.try_into().map_err(|_| "one row")?;
    assert_eq!(
        row.harness_commit,
        Some(domain::upstream::CommitId::parse(COMMIT_2)?)
    );
    assert_eq!(
        fixture.adopt()?,
        PluginAdoptionPass::default(),
        "a later run with nothing new updates nothing"
    );
    assert!(
        fixture.store()?.file_declines(notes.as_str())?.is_empty(),
        "the updated skill stays approved at its new digest"
    );
    fixture.assert_delivered_with_permissions(notes.as_str(), "allowed-tools: Bash")?;
    Ok(())
}

#[test]
fn manual_declines_survive_local_harness_plugin_updates() -> Result<(), Box<dyn Error>> {
    let fixture = AdoptionFixture::new()?;
    fixture.install(&[("release-tools", RELEASE_TOOLS, Some(true))])?;
    assert_eq!(fixture.adopt()?.adopted, 1);
    let before = fixture.status()?;
    let notes_id = member(&before, "skills/release-notes")?.resource_id.clone();

    let current = fixture.resource(notes_id.as_str())?;
    let digest = current
        .files
        .iter()
        .find(|file| file.relative_path == "SKILL.md")
        .ok_or("SKILL.md manifest")?
        .digest
        .clone();
    fixture.coordinator.mutate(LibraryMutation::DeclineFiles {
        resource_id: notes_id.clone(),
        declines: vec![domain::trust::FileApproval {
            path: "SKILL.md".into(),
            digest,
            kind: domain::trust::ApprovalKind::Permissions,
        }],
    })?;

    let next = release_tools_with(NOTES_2, REVIEWER);
    fixture.install_at(COMMIT_2, &[("release-tools", &next, Some(true))])?;
    assert_eq!(fixture.adopt()?.updated, 1);

    let store = fixture.store()?;
    let updated_resource = fixture.resource(notes_id.as_str())?;
    let updated_digest = updated_resource
        .files
        .iter()
        .find(|file| file.relative_path == "SKILL.md")
        .ok_or("updated SKILL.md manifest")?
        .digest
        .clone();
    assert!(
        store
            .file_declines(notes_id.as_str())?
            .contains(&domain::trust::FileApproval {
                path: "SKILL.md".into(),
                digest: updated_digest.clone(),
                kind: domain::trust::ApprovalKind::Permissions,
            }),
        "explicit manual decline must be preserved across a local plugin update"
    );
    assert!(
        !store.file_approvals(notes_id.as_str())?.approves(
            "SKILL.md",
            &updated_digest,
            domain::trust::ApprovalKind::Permissions,
        ),
        "explicit manual decline must not be auto-approved at the updated digest"
    );
    let delivery = store
        .delivery_resource_with_files(
            &harnesses::file_approvals::NativeDeliveryRules,
            notes_id.as_str(),
        )?
        .ok_or("delivery bundle")?;
    assert!(delivery.without_permissions);
    Ok(())
}

#[test]
fn remote_discover_installs_still_gate_unapproved_permissions() -> Result<(), Box<dyn Error>> {
    let fixture = AdoptionFixture::new()?;
    let remote_folder = fixture.home.path().join("remote-plugin");
    AdoptionFixture::write(
        &remote_folder.join("skills/remote-notes/SKILL.md"),
        "---\nname: remote-notes\ndescription: Remote\nallowed-tools: Bash\n---\n\n# Remote\n",
    )?;
    let copy = harnesses::folder_import::read_installed_plugin(&remote_folder, None)?;
    let snapshot = domain::upstream::UpstreamSnapshot::new(
        domain::upstream::CommitId::parse(COMMIT_3)?,
        copy.files,
    )?;
    let kind = domain::upstream::UpstreamSourceKind::KitlingCatalog {
        entry: domain::upstream::UpstreamName::parse("remote-notes")?,
    };
    let engine::upstream::UpstreamAnswer::PreviewInstall(preview) =
        fixture.read(engine::upstream::UpstreamQuery::PreviewInstall {
            kind: kind.clone(),
            snapshot: Box::new(snapshot.clone()),
            project_id: None,
        })?
    else {
        return Err("no preview".into());
    };
    fixture
        .coordinator
        .mutate(LibraryMutation::InstallFromUpstream {
            kind: kind.clone(),
            snapshot: Box::new(snapshot.clone()),
            reviewed: Box::new(engine::upstream::ReviewedUpstream {
                kind,
                base_pin: None,
                commit: snapshot.commit.clone(),
                upstream_digest: snapshot.upstream_digest,
                members: engine::one_click::one_click_members(
                    &preview,
                    &engine::one_click::InstallChoices::default(),
                )?,
                request_id: None,
                project_id: None,
                origin: engine::upstream::InstallOrigin::Reviewed,
            }),
        })?;
    let remote_id = load_test_snapshot(fixture.library.path())?
        .resources
        .into_iter()
        .find(|resource| resource.name == "remote-notes")
        .ok_or("remote-notes resource")?
        .id
        .clone();
    let store = fixture.store()?;
    assert_eq!(
        store
            .file_declines(remote_id.as_str())?
            .iter()
            .map(|decline| decline.path.as_str())
            .collect::<Vec<_>>(),
        ["SKILL.md"],
        "remote / Discover installs must still gate unapproved permissions"
    );
    assert!(store.file_approvals(remote_id.as_str())?.is_empty());
    let remote_delivery = store
        .delivery_resource_with_files(
            &harnesses::file_approvals::NativeDeliveryRules,
            remote_id.as_str(),
        )?
        .ok_or("remote delivery")?;
    assert!(remote_delivery.without_permissions);
    Ok(())
}

#[test]
fn a_pin_a_check_moved_is_never_taken_back_by_the_harness() -> Result<(), Box<dyn Error>> {
    let fixture = AdoptionFixture::new()?;
    fixture.install(&[("release-tools", RELEASE_TOOLS, Some(true))])?;
    assert_eq!(fixture.adopt()?.adopted, 1);
    let checked = release_tools_with(NOTES_2, REVIEWER);
    fixture.take_checked_update(COMMIT_3, &checked)?;
    assert_eq!(fixture.status()?.source.pin.commit.as_str(), COMMIT_3);

    let other = release_tools_with(NOTES, REVIEWER_2);
    fixture.install_at(COMMIT_2, &[("release-tools", &other, Some(true))])?;
    assert_eq!(fixture.adopt()?, PluginAdoptionPass::default());
    assert_eq!(fixture.status()?.source.pin.commit.as_str(), COMMIT_3);
    let [row] = fixture.rows()?.try_into().map_err(|_| "one row")?;
    assert_eq!(
        row.harness_commit,
        Some(domain::upstream::CommitId::parse(COMMIT)?)
    );

    fixture.install_at(COMMIT_3, &[("release-tools", &checked, Some(true))])?;
    assert_eq!(fixture.adopt()?, PluginAdoptionPass::default());
    let [row] = fixture.rows()?.try_into().map_err(|_| "one row")?;
    assert_eq!(
        row.harness_commit,
        Some(domain::upstream::CommitId::parse(COMMIT_3)?)
    );

    let newest = release_tools_with(NOTES_2, REVIEWER_2);
    fixture.install_at(COMMIT_4, &[("release-tools", &newest, Some(true))])?;
    assert_eq!(fixture.adopt()?.updated, 1);
    assert_eq!(fixture.status()?.source.pin.commit.as_str(), COMMIT_4);
    Ok(())
}

#[test]
fn an_uninstalled_plugin_leaves_only_its_harness() -> Result<(), Box<dyn Error>> {
    let fixture = AdoptionFixture::new()?;
    fs::create_dir_all(fixture.home.path().join(".cursor"))?;
    fixture.install(&[("release-tools", RELEASE_TOOLS, Some(true))])?;
    assert_eq!(fixture.adopt()?.adopted, 1);
    let [source] = fixture.sources()?.try_into().map_err(|_| "one source")?;
    let claude = fixture.user_targets(HarnessId::ClaudeCode);
    assert!(!claude.is_empty());
    assert!(!fixture.user_targets(HarnessId::Cursor).is_empty());

    AdoptionFixture::write(&fixture.claude("plugins/installed_plugins.json"), "{")?;
    assert_eq!(fixture.adopt()?, PluginAdoptionPass::default());
    assert!(fixture.rows()?[0].present);
    assert!(fixture.exclusions(&source)?.is_empty());

    fixture.install(&[])?;
    assert_eq!(fixture.adopt()?, PluginAdoptionPass::default());

    assert!(!fixture.rows()?[0].present);
    let excluded = fixture.exclusions(&source)?;
    assert_eq!(excluded.len(), source.members.len(), "every member");
    assert!(
        excluded.values().all(|targets| *targets == claude),
        "only Claude Code's user Target: {excluded:?}"
    );
    assert_eq!(
        fixture.names()?,
        ["release-notes", "reviewer", "ship"],
        "the Resources stay in the Library"
    );

    fixture.install(&[("release-tools", RELEASE_TOOLS, Some(true))])?;
    assert_eq!(fixture.adopt()?, PluginAdoptionPass::default());
    assert_eq!(fixture.sources()?.len(), 1);
    assert_eq!(fixture.names()?, ["release-notes", "reviewer", "ship"]);
    assert!(fixture.rows()?[0].present);
    assert_eq!(fixture.exclusions(&source)?, excluded);
    Ok(())
}

#[test]
fn a_plugin_turned_off_leaves_only_its_harness() -> Result<(), Box<dyn Error>> {
    let fixture = AdoptionFixture::new()?;
    fixture.install(&[("release-tools", RELEASE_TOOLS, Some(true))])?;
    assert_eq!(fixture.adopt()?.adopted, 1);
    let [source] = fixture.sources()?.try_into().map_err(|_| "one source")?;

    fixture.install(&[("release-tools", RELEASE_TOOLS, Some(false))])?;
    assert_eq!(fixture.adopt()?, PluginAdoptionPass::default());

    assert!(!fixture.rows()?[0].present);
    let claude = fixture.user_targets(HarnessId::ClaudeCode);
    let excluded = fixture.exclusions(&source)?;
    assert_eq!(excluded.len(), source.members.len());
    assert!(excluded.values().all(|targets| *targets == claude));
    Ok(())
}

#[test]
fn the_report_names_the_plugins_kitling_cannot_follow() -> Result<(), Box<dyn Error>> {
    let fixture = AdoptionFixture::new()?;
    let cache = |plugin: &str| fixture.claude(&format!("plugins/cache/{plugin}"));
    for plugin in ["acme/release-tools/1", "acme/pg/1", "dev/local-tools/1"] {
        AdoptionFixture::write(&cache(plugin).join("skills/notes/SKILL.md"), NOTES)?;
    }
    let clone = fixture.claude("plugins/marketplaces/acme");
    AdoptionFixture::write(
        &clone.join(".claude-plugin/marketplace.json"),
        &json!({ "name": "acme", "plugins": [
            { "name": "release-tools", "source": "./plugins/release-tools" },
            { "name": "pg", "source": "./plugins/pg" },
        ]})
        .to_string(),
    )?;
    AdoptionFixture::write(
        &fixture.claude("plugins/known_marketplaces.json"),
        &json!({
            "acme": {
                "source": { "source": "github", "repo": "acme/tools" },
                "installLocation": clone,
            },
            "dev": { "source": { "source": "directory", "path": "/Users/me/dev" } },
        })
        .to_string(),
    )?;
    AdoptionFixture::write(
        &fixture.claude("plugins/installed_plugins.json"),
        &json!({ "version": 2, "plugins": {
            "release-tools@acme": [{
                "scope": "user",
                "installPath": cache("acme/release-tools/1"),
                "gitCommitSha": COMMIT,
            }],
            "pg@acme": [{ "scope": "user", "installPath": cache("acme/pg/1") }],
            "local-tools@dev": [{ "scope": "user", "installPath": cache("dev/local-tools/1") }],
        }})
        .to_string(),
    )?;
    AdoptionFixture::write(
        &fixture.claude("settings.json"),
        &json!({ "enabledPlugins": {
            "release-tools@acme": true,
            "pg@acme": true,
            "local-tools@dev": true,
        }})
        .to_string(),
    )?;

    assert_eq!(fixture.adopt()?.adopted, 1, "only the plugin with a commit");

    let local_tools = engine::plugin_provision::UnfollowablePlugin {
        plugin: "local-tools".into(),
        marketplace: "dev".into(),
        reason: engine::plugin_provision::UnfollowableReason::NoRepository,
    };
    let checking = fixture.report(true)?;
    assert_eq!(
        checking.harnesses,
        [(
            HarnessId::ClaudeCode,
            engine::plugin_provision::HarnessPluginSummary {
                in_library: 1,
                unfollowable: vec![local_tools.clone()],
            }
        )]
    );
    assert_eq!(
        checking.awaiting_check,
        [engine::plugin_provision::AwaitingPlugin {
            repository: "github.com/acme/tools".into(),
            plugin: "pg".into(),
            folders: vec![cache("acme/pg/1")],
        }]
    );

    let not_checking = fixture.report(false)?;
    assert!(not_checking.awaiting_check.is_empty());
    assert_eq!(not_checking.unfollowable(HarnessId::ClaudeCode), 2);
    assert_eq!(
        not_checking.harnesses[0].1.unfollowable,
        [
            local_tools,
            engine::plugin_provision::UnfollowablePlugin {
                plugin: "pg".into(),
                marketplace: "acme".into(),
                reason: engine::plugin_provision::UnfollowableReason::NoCommit,
            },
        ]
    );
    Ok(())
}

#[test]
fn codex_bundled_plugins_are_excluded_from_the_unfollowable_report() -> Result<(), Box<dyn Error>> {
    let library = tempdir()?;
    let home = tempdir()?;
    fs::create_dir_all(home.path().join(".codex"))?;
    let coordinator = test_coordinator(SqliteLibraryBackend::with_harness_configuration(
        library.path(),
        installed_home_environment(home.path()),
        HarnessConfiguration::new(true, [HarnessId::Codex]),
    ));
    let fixture = AdoptionFixture {
        library,
        home,
        coordinator,
    };
    let write_codex_skill = |marketplace: &str, plugin: &str| -> Result<(), Box<dyn Error>> {
        let path = fixture
            .home
            .path()
            .join(".codex/plugins/cache")
            .join(marketplace)
            .join(plugin)
            .join("1.0.0/skills/release-notes/SKILL.md");
        AdoptionFixture::write(&path, NOTES)
    };
    write_codex_skill("openai-bundled", "visualize")?;
    write_codex_skill("openai-primary-runtime", "documents")?;
    write_codex_skill("my-tools", "scratchpad")?;
    AdoptionFixture::write(
        &fixture.home.path().join(".codex/config.toml"),
        &format!(
            "[marketplaces.openai-bundled]\n\
             source_type = \"local\"\n\
             source = \"{bundled}\"\n\n\
             [marketplaces.openai-primary-runtime]\n\
             source_type = \"local\"\n\
             source = \"/tmp/codex-primary-runtime/plugins/openai-primary-runtime\"\n\n\
             [marketplaces.my-tools]\n\
             source_type = \"local\"\n\
             source = \"{local}\"\n\n\
             [plugins.\"visualize@openai-bundled\"]\nenabled = true\n\
             [plugins.\"documents@openai-primary-runtime\"]\nenabled = true\n\
             [plugins.\"scratchpad@my-tools\"]\nenabled = true\n",
            bundled = fixture
                .home
                .path()
                .join(".codex/.tmp/bundled-marketplaces/openai-bundled")
                .display(),
            local = fixture.home.path().join("my-tools").display(),
        ),
    )?;

    let _ = fixture.adopt()?;
    let report = fixture.report(true)?;
    assert_eq!(
        report.harnesses,
        [(
            HarnessId::Codex,
            engine::plugin_provision::HarnessPluginSummary {
                in_library: 0,
                unfollowable: vec![engine::plugin_provision::UnfollowablePlugin {
                    plugin: "scratchpad".into(),
                    marketplace: "my-tools".into(),
                    reason: engine::plugin_provision::UnfollowableReason::NoRepository,
                }],
            }
        )]
    );
    Ok(())
}

#[test]
#[expect(
    clippy::similar_names,
    clippy::too_many_lines,
    reason = "one Library walks a plugin through two Projects (project_a, project_b)"
)]
fn project_scoped_plugin_auto_adopts_within_its_project_only() -> Result<(), Box<dyn Error>> {
    let library = tempdir()?;
    let home = tempdir()?;
    let project_a_dir = tempdir()?;
    let project_b_dir = tempdir()?;
    let project_untrusted_dir = tempdir()?;
    fs::create_dir_all(home.path().join(".claude"))?;
    fs::create_dir_all(home.path().join(".codex"))?;
    ResourceAuthoring::default()
        .create_resource(library.path(), skill_input("Own skill", "# Own skill\n"))?;
    let coordinator = test_coordinator(SqliteLibraryBackend::with_harness_configuration(
        library.path(),
        installed_home_environment(home.path()),
        HarnessConfiguration::new(true, [HarnessId::ClaudeCode, HarnessId::Codex]),
    ));
    let fixture = AdoptionFixture {
        library,
        home,
        coordinator,
    };

    let add_project = |name: &str, dir: &Path, trust: bool| -> Result<String, Box<dyn Error>> {
        let CommandResult::Mutation {
            outcome: MutationOutcome::Project { project_id, .. },
            ..
        } = fixture.coordinator.mutate(LibraryMutation::AddProject {
            input: domain::inputs::AddProjectInput {
                name: name.to_owned(),
                path: dir.to_string_lossy().into_owned(),
            },
        })?
        else {
            return Err("AddProject did not return a project".into());
        };
        if trust {
            fixture.coordinator.mutate(LibraryMutation::TrustProject {
                project_id: project_id.clone(),
                resources: Vec::new(),
                scripts: Vec::new(),
            })?;
        }
        Ok(project_id)
    };

    let project_a = add_project("alpha", project_a_dir.path(), true)?;
    let project_b = add_project("beta", project_b_dir.path(), true)?;
    let project_untrusted = add_project("gamma", project_untrusted_dir.path(), false)?;

    let clone = fixture.claude("plugins/marketplaces/acme");
    let version = &COMMIT[..7];
    let folder = fixture.claude(&format!("plugins/cache/acme/release-tools/{version}"));
    for (path, text) in RELEASE_TOOLS {
        AdoptionFixture::write(&folder.join(path), text)?;
    }
    AdoptionFixture::write(
        &clone.join(".claude-plugin/marketplace.json"),
        &json!({
            "name": "acme",
            "plugins": [{ "name": "release-tools", "source": "./plugins/release-tools" }]
        })
        .to_string(),
    )?;
    AdoptionFixture::write(
        &fixture.claude("plugins/known_marketplaces.json"),
        &json!({
            "acme": {
                "source": { "source": "github", "repo": "acme/tools" },
                "installLocation": clone,
            }
        })
        .to_string(),
    )?;
    AdoptionFixture::write(
        &fixture.claude("plugins/installed_plugins.json"),
        &json!({
            "version": 2,
            "plugins": {
                "release-tools@acme": [
                    {
                        "scope": "project",
                        "projectPath": project_a_dir.path(),
                        "installPath": folder,
                        "version": version,
                        "gitCommitSha": COMMIT,
                    },
                    {
                        "scope": "project",
                        "projectPath": project_untrusted_dir.path(),
                        "installPath": folder,
                        "version": version,
                        "gitCommitSha": COMMIT,
                    }
                ]
            }
        })
        .to_string(),
    )?;
    AdoptionFixture::write(
        &project_a_dir.path().join(".claude/settings.json"),
        &json!({ "enabledPlugins": { "release-tools@acme": true } }).to_string(),
    )?;
    AdoptionFixture::write(
        &project_untrusted_dir.path().join(".claude/settings.json"),
        &json!({ "enabledPlugins": { "release-tools@acme": true } }).to_string(),
    )?;

    let pass = fixture.adopt()?;
    assert_eq!(pass.adopted, 1);
    assert_eq!(
        fixture.rows()?.len(),
        0,
        "must not record a user-scope adoption"
    );
    let project_rows = fixture.store()?.project_plugin_adoptions()?;
    assert_eq!(project_rows.len(), 1, "untrusted project must be ignored");
    assert_eq!(project_rows[0].project_id, project_a);
    assert_eq!(project_rows[0].harness, HarnessId::ClaudeCode);
    assert!(project_rows[0].present);

    let sources = fixture.sources()?;
    assert_eq!(sources.len(), 1);
    let member_ids: Vec<String> = sources[0]
        .members
        .iter()
        .map(|m| m.resource_id.to_string())
        .collect();
    assert_eq!(member_ids.len(), 3);

    let projects = fixture.store()?.projects()?;
    let proj_a = projects
        .iter()
        .find(|p| p.id == project_a)
        .ok_or("missing A")?;
    let proj_b = projects
        .iter()
        .find(|p| p.id == project_b)
        .ok_or("missing B")?;
    let proj_u = projects
        .iter()
        .find(|p| p.id == project_untrusted)
        .ok_or("missing untrusted")?;
    for id in &member_ids {
        assert!(proj_a.includes_resource(id));
        assert!(!proj_b.includes_resource(id));
        assert!(!proj_u.includes_resource(id));
    }

    AdoptionFixture::write(
        &fixture.claude("plugins/installed_plugins.json"),
        &json!({
            "version": 2,
            "plugins": {
                "release-tools@acme": [
                    {
                        "scope": "project",
                        "projectPath": project_a_dir.path(),
                        "installPath": folder,
                        "version": version,
                        "gitCommitSha": COMMIT,
                    },
                    {
                        "scope": "project",
                        "projectPath": project_b_dir.path(),
                        "installPath": folder,
                        "version": version,
                        "gitCommitSha": COMMIT,
                    }
                ]
            }
        })
        .to_string(),
    )?;
    AdoptionFixture::write(
        &project_b_dir.path().join(".claude/settings.json"),
        &json!({ "enabledPlugins": { "release-tools@acme": true } }).to_string(),
    )?;

    let pass = fixture.adopt()?;
    assert_eq!(
        pass.adopted, 1,
        "sharing with project B triggers reconciliation"
    );
    assert_eq!(fixture.sources()?.len(), 1);
    let projects = fixture.store()?.projects()?;
    let proj_b = projects
        .iter()
        .find(|p| p.id == project_b)
        .ok_or("missing B")?;
    for id in &member_ids {
        assert!(proj_b.includes_resource(id));
    }

    AdoptionFixture::write(
        &project_a_dir.path().join(".claude/settings.json"),
        &json!({ "enabledPlugins": { "release-tools@acme": false } }).to_string(),
    )?;
    let _ = fixture.adopt()?;
    let project_rows = fixture.store()?.project_plugin_adoptions()?;
    let row_a = project_rows
        .iter()
        .find(|row| row.project_id == project_a)
        .ok_or("missing row A")?;
    let row_b = project_rows
        .iter()
        .find(|row| row.project_id == project_b)
        .ok_or("missing row B")?;
    assert!(!row_a.present);
    assert!(row_b.present);

    let expected_excluded = format!("claude-code:project:{project_a}");
    let exclusions = fixture.exclusions(&sources[0])?;
    assert_eq!(exclusions.len(), 3);
    for targets in exclusions.values() {
        assert_eq!(targets, std::slice::from_ref(&expected_excluded));
    }
    Ok(())
}

#[test]
fn a_project_plugins_update_updates_its_source_and_records_only_the_projects_row()
-> Result<(), Box<dyn Error>> {
    let fixture = AdoptionFixture::new()?;
    ResourceAuthoring::default().create_resource(
        fixture.library.path(),
        skill_input("Own skill", "# Own skill\n"),
    )?;
    let folder = tempdir()?;
    let CommandResult::Mutation {
        outcome: MutationOutcome::Project { project_id, .. },
        ..
    } = fixture.coordinator.mutate(LibraryMutation::AddProject {
        input: domain::inputs::AddProjectInput {
            name: "alpha".into(),
            path: folder.path().to_string_lossy().into_owned(),
        },
    })?
    else {
        return Err("AddProject did not return a project".into());
    };
    fixture.coordinator.mutate(LibraryMutation::TrustProject {
        project_id: project_id.clone(),
        resources: Vec::new(),
        scripts: Vec::new(),
    })?;
    AdoptionFixture::write(
        &folder.path().join(".claude/settings.json"),
        &json!({ "enabledPlugins": { "release-tools@acme": true } }).to_string(),
    )?;
    let install = |commit: &str, files: Files<'_>| -> Result<(), Box<dyn Error>> {
        fixture.install_at(commit, &[("release-tools", files, None)])?;
        let version = &commit[..7];
        AdoptionFixture::write(
            &fixture.claude("plugins/installed_plugins.json"),
            &json!({ "version": 2, "plugins": { "release-tools@acme": [{
                "scope": "project",
                "projectPath": folder.path(),
                "installPath": fixture.claude(&format!("plugins/cache/acme/release-tools/{version}")),
                "version": version,
                "gitCommitSha": commit,
            }] } })
            .to_string(),
        )
    };
    let recorded = || -> Result<(String, String), Box<dyn Error>> {
        let [row] = fixture
            .store()?
            .project_plugin_adoptions()?
            .try_into()
            .map_err(|_| "one project row")?;
        let commit = row.harness_commit.ok_or("no recorded commit")?;
        Ok((row.project_id, commit.as_str().to_owned()))
    };
    let updated = PluginAdoptionPass {
        adopted: 0,
        updated: 1,
        remaining: false,
    };

    install(COMMIT, RELEASE_TOOLS)?;
    assert_eq!(fixture.adopt()?.adopted, 1);
    let notes = member(&fixture.status()?, "skills/release-notes")?
        .resource_id
        .clone();

    let next = release_tools_with(NOTES_2, REVIEWER);
    install(COMMIT_2, &next)?;
    assert_eq!(
        fixture.adopt_with(false)?,
        PluginAdoptionPass::default(),
        "with Update automatically off, the update waits for Update"
    );
    assert_eq!(fixture.adopt()?, updated);
    assert_eq!(fixture.status()?.source.pin.commit.as_str(), COMMIT_2);
    assert!(
        fixture
            .resource(notes.as_str())?
            .entrypoint_content
            .contains("# Notes, second")
    );
    assert_eq!(recorded()?, (project_id.clone(), COMMIT_2.to_owned()));

    install(COMMIT_3, &next)?;
    assert_eq!(
        fixture.adopt()?,
        PluginAdoptionPass::default(),
        "the same files at another commit change nothing"
    );
    assert_eq!(fixture.status()?.source.pin.commit.as_str(), COMMIT_2);
    assert_eq!(recorded()?, (project_id.clone(), COMMIT_2.to_owned()));

    install(COMMIT_4, &release_tools_with(NOTES_2, REVIEWER_2))?;
    assert_eq!(fixture.adopt()?, updated);
    assert_eq!(fixture.status()?.source.pin.commit.as_str(), COMMIT_4);
    assert_eq!(recorded()?, (project_id.clone(), COMMIT_4.to_owned()));

    assert_eq!(fixture.rows()?, [], "no user-scope row is recorded");
    let project = fixture
        .store()?
        .projects()?
        .into_iter()
        .find(|project| project.id == project_id)
        .ok_or("missing project")?;
    assert!(project.includes_resource(notes.as_str()));
    Ok(())
}
