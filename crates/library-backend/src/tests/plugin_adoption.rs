//! Harness plugins brought into the Library on their own (auto-adoption): from Claude Code's own
//! records, clone, and cache, with the one-click defaults, recorded once per plugin.

use super::*;
use engine::commands::{CommandResult, LibraryCommand};
use engine::plugin_provision::PluginAdoptionPass;
use storage::library_store::harness_plugin_adoptions::HarnessPluginAdoption;
use storage::library_store::upstream_sources::StoredUpstreamSource;

const COMMIT: &str = "f8c5e7a1dcb71b10cb74586224b5401f3de5db28";
/// A skill asking for a permission, which arrives declined.
const NOTES: &str = "---\nname: release-notes\ndescription: Write release notes\nallowed-tools: Bash\n---\n\n# Notes\n";
const REVIEWER: &str = "---\nname: reviewer\ndescription: Reviews code\n---\n\nReview it.\n";
const SHIP: &str = "---\ndescription: Ship the release\n---\n\nShip it.\n";

type Files<'a> = &'a [(&'a str, &'a str)];

/// `release-tools`: a skill, an agent, and a command.
const RELEASE_TOOLS: Files<'static> = &[
    (".claude-plugin/plugin.json", r#"{"name": "release-tools"}"#),
    ("skills/release-notes/SKILL.md", NOTES),
    ("agents/reviewer.md", REVIEWER),
    ("commands/ship.md", SHIP),
];

/// A member's path in its plugin (`""` for a plugin of one root skill).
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
        let library = tempdir()?;
        let home = tempdir()?;
        fs::create_dir_all(home.path().join(".claude"))?;
        let coordinator = LibraryCoordinator::new(
            LibraryId::from_u128(1),
            SqliteLibraryBackend::with_harness_configuration(
                library.path(),
                HarnessEnvironment::for_home(home.path()),
                HarnessConfiguration::new(true, [HarnessId::ClaudeCode]),
            ),
            CoordinatorConfig::default(),
        );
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

    /// Claude Code installed `plugins` (name and files) for the user from the `acme`
    /// marketplace (`github.com/acme/tools`) at [`COMMIT`], as `claude plugin install` records
    /// them: the cache folder (with a session's `.in_use` marker), the clone listing each one,
    /// and `enabled` in the user's settings (`None` leaves the plugin out of them).
    fn install(&self, plugins: &[(&str, Files<'_>, Option<bool>)]) -> Result<(), Box<dyn Error>> {
        let clone = self.claude("plugins/marketplaces/acme");
        let mut records = serde_json::Map::new();
        let mut entries = Vec::new();
        let mut enabled = serde_json::Map::new();
        for (name, files, enable) in plugins {
            let folder = self.claude(&format!("plugins/cache/acme/{name}/1.0.0"));
            for (path, text) in *files {
                Self::write(&folder.join(path), text)?;
            }
            Self::write(&folder.join(".in_use/4242"), "4242")?;
            records.insert(
                format!("{name}@acme"),
                json!([{
                    "scope": "user",
                    "installPath": folder,
                    "version": "1.0.0",
                    "gitCommitSha": COMMIT,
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

    /// Observes the plugins, then runs one adoption run.
    fn adopt(&self) -> Result<PluginAdoptionPass, Box<dyn Error>> {
        self.coordinator.execute(LibraryCommand::ObservePlugins {
            generation: self.coordinator.current_generation()?,
        })?;
        let CommandResult::PluginsAdopted { pass } =
            self.coordinator
                .execute(LibraryCommand::AdoptHarnessPlugins {
                    generation: self.coordinator.current_generation()?,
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

    fn names(&self) -> Result<Vec<String>, Box<dyn Error>> {
        let mut names = load_test_snapshot(self.library.path())?
            .resources
            .into_iter()
            .map(|resource| resource.name.clone())
            .collect::<Vec<_>>();
        names.sort();
        Ok(names)
    }

    /// Imports a folder holding `skill` as its `SKILL.md`, as Install from a folder does.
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
        } = self.coordinator.execute(LibraryCommand::Mutate {
            generation: self.coordinator.current_generation()?,
            mutation: LibraryMutation::ImportFolder {
                path: folder.display().to_string(),
                project_id: None,
                reviewed: Box::new(engine::install_preview::ReviewedInstall {
                    bundle_digest: Some(preview.bundle_digest),
                    ..engine::install_preview::ReviewedInstall::default()
                }),
            },
        })?
        else {
            return Err("the folder was not imported".into());
        };
        Ok(resource_id)
    }
}

/// An enabled plugin becomes one source from Claude Code's own files: pinned to the commit
/// Claude Code installed, read from the clone's catalog entry, every member brought in with its
/// permission declined, its marketplace not followed, and counted as checked so no network
/// check is due at once.
#[test]
fn an_enabled_plugin_becomes_a_source_from_the_harness_files() -> Result<(), Box<dyn Error>> {
    let fixture = AdoptionFixture::new()?;
    fixture.install(&[("release-tools", RELEASE_TOOLS, Some(true))])?;

    let pass = fixture.adopt()?;

    assert_eq!(
        pass,
        PluginAdoptionPass {
            adopted: 1,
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
    assert_eq!(
        store
            .file_declines(&notes.resource_id)?
            .iter()
            .map(|decline| decline.path.as_str())
            .collect::<Vec<_>>(),
        ["SKILL.md"],
        "its permission arrives declined"
    );
    assert!(store.file_approvals(&notes.resource_id)?.is_empty());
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

/// A name the Library already has with other content stays the user's, and one with the same
/// files is linked: no Resource changes, and nothing installs under another name.
#[test]
fn a_user_copy_is_kept_and_the_same_bytes_are_linked() -> Result<(), Box<dyn Error>> {
    let fixture = AdoptionFixture::new()?;
    let theirs = "---\nname: release-notes\ndescription: Mine\n---\n\n# My notes\n";
    let edited = fixture.import_skill("release-notes", theirs)?;
    let same = "---\nname: changelog\ndescription: Keep a changelog\n---\n\n# Changelog\n";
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
    assert!(
        !followers.contains_key("skills/release-notes"),
        "their own release-notes does not follow the plugin"
    );
    assert_eq!(
        fixture.names()?,
        ["changelog", "release-notes", "reviewer"],
        "no second release-notes"
    );
    let after = load_test_snapshot(fixture.library.path())?;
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

/// Removing the source a plugin was brought in as declines it: later runs never bring it back,
/// and a second run over the same plugins does nothing.
#[test]
fn a_removed_source_declines_the_plugin_and_runs_repeat_nothing() -> Result<(), Box<dyn Error>> {
    let fixture = AdoptionFixture::new()?;
    fixture.install(&[("release-tools", RELEASE_TOOLS, Some(true))])?;
    assert_eq!(fixture.adopt()?.adopted, 1);
    assert_eq!(fixture.adopt()?, PluginAdoptionPass::default());
    assert_eq!(fixture.sources()?.len(), 1);

    let source_id = fixture.sources()?[0].id.clone();
    fixture.coordinator.execute(LibraryCommand::Mutate {
        generation: fixture.coordinator.current_generation()?,
        mutation: LibraryMutation::RemoveUpstreamSource { source_id },
    })?;
    // Claude Code touches its records again: the next observation reads them anew.
    fixture.install(&[("release-tools", RELEASE_TOOLS, Some(true))])?;

    assert_eq!(fixture.adopt()?, PluginAdoptionPass::default());
    assert!(fixture.sources()?.is_empty());
    let [row] = fixture.rows()?.try_into().map_err(|_| "one row")?;
    assert_eq!(row.source_id, None, "declined");
    Ok(())
}

/// A plugin the Library already follows (moved into Kitling before) only gets its row: no second
/// source, and its Resources keep their versions.
#[test]
fn a_plugin_already_followed_is_recorded_without_a_change() -> Result<(), Box<dyn Error>> {
    let fixture = AdoptionFixture::new()?;
    fixture.install(&[("release-tools", RELEASE_TOOLS, Some(true))])?;
    let folder = fixture.claude("plugins/cache/acme/release-tools/1.0.0");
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
    fixture.coordinator.execute(LibraryCommand::Mutate {
        generation: fixture.coordinator.current_generation()?,
        mutation: LibraryMutation::InstallFromUpstream {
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
        },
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
    Ok(())
}

/// Only a plugin the user enabled is brought in: one Claude Code installed but whose
/// `enabledPlugins` entry is unset stays off in Claude Code, and so stays out; so does one
/// turned off.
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

/// A run brings in a few plugins and says more wait, so a user write never waits behind the
/// whole first pass; the next run brings in the rest.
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
            remaining: true
        }
    );
    assert_eq!(
        fixture.adopt()?,
        PluginAdoptionPass {
            adopted: 1,
            remaining: false
        }
    );
    assert_eq!(
        fixture.sources()?.len(),
        crate::plugin_adoption::MAX_ADOPTIONS_PER_RUN + 1
    );
    Ok(())
}
