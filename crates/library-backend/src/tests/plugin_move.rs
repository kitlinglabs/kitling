//! A user's own Claude Code copy stays theirs beside Kitling's plugin until they take it over,
//! which moves it into the plugin; Kitling's own copies in a former plugin folder move on their own.

use super::*;
use engine::commands::{CommandResult, LibraryCommand};

const SKILL: &str = "---\nname: pr-review\ndescription: Review a diff\n---\n\n# Review\n";

struct MoveFixture {
    library: tempfile::TempDir,
    home: tempfile::TempDir,
    /// The adopted copy's folder, relative to the home folder.
    own: &'static str,
    environment: HarnessEnvironment,
    coordinator: LibraryCoordinator<SqliteLibraryBackend>,
}

impl MoveFixture {
    /// A Library that adopted `~/.claude/skills/pr-review`.
    fn adopted() -> Result<Self, Box<dyn Error>> {
        Self::adopted_at(".claude/skills/pr-review", |_| Ok(()))
    }

    /// A Library that adopted the skill at `own` (relative to the home folder), after
    /// `prepare` set up the home folder.
    fn adopted_at(
        own: &'static str,
        prepare: impl FnOnce(&Path) -> std::io::Result<()>,
    ) -> Result<Self, Box<dyn Error>> {
        let library = tempdir()?;
        let home = tempdir()?;
        prepare(home.path())?;
        let own_folder = home.path().join(own);
        fs::create_dir_all(&own_folder)?;
        fs::write(own_folder.join("SKILL.md"), SKILL)?;
        let environment = HarnessEnvironment::for_home(home.path());
        let coordinator = LibraryCoordinator::new(
            LibraryId::from_u128(1),
            SqliteLibraryBackend::with_harness_configuration(
                library.path(),
                environment.clone(),
                HarnessConfiguration::new(true, [HarnessId::ClaudeCode]),
            ),
            CoordinatorConfig::default(),
        );
        let scan = harnesses::discovery::discover_native_resources(&environment, &[])?;
        coordinator.execute(LibraryCommand::Mutate {
            generation: coordinator.current_generation()?,
            mutation: LibraryMutation::AdoptNativeResources {
                candidates: scan.candidates.into_boxed_slice(),
            },
        })?;
        coordinator.execute(LibraryCommand::ObservePlugins {
            generation: coordinator.current_generation()?,
        })?;
        Ok(Self {
            library,
            home,
            own,
            environment,
            coordinator,
        })
    }

    fn own_copy(&self) -> PathBuf {
        self.home.path().join(self.own).join("SKILL.md")
    }

    fn plugin_copy(&self) -> PathBuf {
        self.home
            .path()
            .join(".claude/skills/kitling/skills/pr-review/SKILL.md")
    }

    /// Installs every Resource the Library holds into Kitling's plugin.
    fn install_into_plugin(&self) -> Result<(), Box<dyn Error>> {
        let mut snapshot = load_test_snapshot(self.library.path())?;
        apply_harness_inventory(&mut snapshot, &self.environment);
        if snapshot.resources.is_empty() {
            return Err("the skill was not adopted".into());
        }
        for resource in &snapshot.resources {
            self.install_resource_into_plugin(&snapshot, resource)?;
        }
        Ok(())
    }

    fn install_resource_into_plugin(
        &self,
        snapshot: &LibrarySnapshot,
        resource: &domain::resource::Resource,
    ) -> Result<(), Box<dyn Error>> {
        let target = snapshot
            .targets
            .iter()
            .find(|target| target.harness == HarnessId::ClaudeCode && target.scope == Scope::User)
            .ok_or("no Claude Code target")?;
        let CommandResult::TargetInstallPlan { plan, .. } =
            self.coordinator
                .execute(LibraryCommand::PrepareInstallPlan {
                    generation: self.coordinator.current_generation()?,
                    resource_id: storage::test_support::test_id::<ResourceId>(resource.id.clone()),
                    target_id: target.id.to_string(),
                    expected_target_root: target
                        .install_root(resource.kind)
                        .to_string_lossy()
                        .into_owned(),
                    precondition: current_precondition(&self.coordinator, &resource.id)?,
                    targets: None,
                })?
        else {
            return Err("expected an install plan".into());
        };
        self.coordinator.execute(LibraryCommand::Mutate {
            generation: self.coordinator.current_generation()?,
            mutation: LibraryMutation::Install {
                plan: Box::new(plan.into_plan()),
            },
        })?;
        Ok(())
    }

    fn refresh(&self) -> Result<(), Box<dyn Error>> {
        self.coordinator.execute(LibraryCommand::Refresh {
            generation: self.coordinator.request_refresh()?,
        })?;
        Ok(())
    }
}

/// The user's own copy never moves on its own, even once the plugin holds the skill: Kitling
/// lists the Target as theirs and delivers nothing there automatically.
#[test]
fn a_users_own_copy_never_moves_on_its_own() -> Result<(), Box<dyn Error>> {
    let fixture = MoveFixture::adopted()?;
    fixture.refresh()?;
    let claude = fixture.claude_target()?;
    assert_eq!(fixture.own_copy_targets()?, std::slice::from_ref(&claude));
    fixture.install_into_plugin()?;
    fixture.refresh()?;

    assert_eq!(
        fs::read_to_string(fixture.own_copy())?,
        SKILL,
        "the copy moved on its own"
    );
    assert!(fixture.plugin_copy().is_file());
    assert_eq!(fixture.own_copy_targets()?, [claude]);
    let snapshot = load_test_snapshot(fixture.library.path())?;
    assert_eq!(snapshot.resources.len(), 1, "the Library keeps the skill");
    Ok(())
}

#[test]
fn a_copy_edited_after_adoption_stays_where_it_is() -> Result<(), Box<dyn Error>> {
    let fixture = MoveFixture::adopted()?;
    fixture.install_into_plugin()?;
    let edited = "---\nname: pr-review\ndescription: Review a diff\n---\n\n# Mine\n";
    fs::write(fixture.own_copy(), edited)?;

    fixture.refresh()?;

    assert_eq!(fs::read_to_string(fixture.own_copy())?, edited);
    Ok(())
}

/// A copy with content the Library does not hold is the user's: Kitling lists the Target as
/// theirs and delivers nothing there.
#[test]
fn an_edited_copy_wins_over_the_plugin_copy() -> Result<(), Box<dyn Error>> {
    let fixture = MoveFixture::adopted()?;
    let edited = "---\nname: pr-review\ndescription: Review a diff\n---\n\n# Mine\n";
    fs::write(fixture.own_copy(), edited)?;

    assert_eq!(fixture.own_copy_targets()?, [fixture.claude_target()?]);
    assert_eq!(fs::read_to_string(fixture.own_copy())?, edited);
    Ok(())
}

/// A copy that holds an older revision of the Resource is still the user's own beside the
/// plugin: it does not move on its own.
#[test]
fn a_copy_of_an_older_revision_stays_the_users_own() -> Result<(), Box<dyn Error>> {
    let fixture = MoveFixture::adopted()?;
    let resource = load_test_snapshot(fixture.library.path())?
        .resources
        .first()
        .ok_or("the skill was not adopted")?
        .clone();
    storage::authoring::ResourceAuthoring::default().update_resource_at_current_head(
        fixture.library.path(),
        domain::inputs::UpdateResourceInput {
            id: resource.id.clone(),
            name: resource.name.clone(),
            description: resource.description.clone(),
            content: "# Edited in Kitling\n".to_owned(),
            tags: resource.tags.clone(),
            invocation_policy: resource.invocation_policy,
        },
    )?;
    assert_eq!(fixture.own_copy_targets()?, [fixture.claude_target()?]);
    let store = storage::library_store::LibraryStore::open(fixture.library.path())?;
    let adopted = &resource.files.first().ok_or("no file")?.digest;
    assert!(store.revision_holds_file(&resource.id, adopted)?);
    assert!(!store.revision_holds_file(&resource.id, "sha256:none")?);

    fixture.install_into_plugin()?;
    fixture.refresh()?;

    assert_eq!(fs::read_to_string(fixture.own_copy())?, SKILL);
    Ok(())
}

/// The person's own link (`~/.claude/skills/socratic-reasoning`, into a marketplace plugin)
/// stays where they made it and is never listed as their own copy; the ordinary copy beside it
/// stays too, since it never moves on its own.
#[cfg(unix)]
#[test]
fn a_linked_copy_and_an_ordinary_copy_both_stay() -> Result<(), Box<dyn Error>> {
    const LINKED_SKILL: &str =
        "---\nname: socratic-reasoning\ndescription: Ask before answering\n---\n\n# Ask\n";
    let fixture = MoveFixture::adopted_at(".claude/skills/pr-review", |home| {
        let target =
            home.join(".claude/plugins/marketplaces/m/plugins/p/skills/socratic-reasoning");
        fs::create_dir_all(&target)?;
        fs::write(target.join("SKILL.md"), LINKED_SKILL)?;
        fs::create_dir_all(home.join(".claude/skills"))?;
        std::os::unix::fs::symlink(&target, home.join(".claude/skills/socratic-reasoning"))
    })?;
    let home = fixture.home.path();
    let link = home.join(".claude/skills/socratic-reasoning");
    let target = home.join(".claude/plugins/marketplaces/m/plugins/p/skills/socratic-reasoning");
    let linked_bytes = fs::read(target.join("SKILL.md"))?;

    fixture.install_into_plugin()?;
    let plugin_skills = home.join(".claude/skills/kitling/skills");
    assert!(
        plugin_skills.join("socratic-reasoning/SKILL.md").is_file(),
        "the plugin holds the linked skill too, so only the link keeps it from moving"
    );
    fixture.refresh()?;

    assert_eq!(
        fs::read_to_string(fixture.own_copy())?,
        SKILL,
        "the ordinary copy moved"
    );
    assert!(fixture.plugin_copy().is_file());
    assert!(
        fs::symlink_metadata(&link).is_ok_and(|metadata| metadata.file_type().is_symlink()),
        "the link was removed"
    );
    assert_eq!(fs::read_link(&link)?, target);
    assert_eq!(fs::read(target.join("SKILL.md"))?, linked_bytes);
    assert_eq!(fs::read(link.join("SKILL.md"))?, linked_bytes);
    assert_eq!(
        tree_names(&target)?,
        ["SKILL.md"],
        "the marketplace folder gained or lost files"
    );
    let statuses = load_test_snapshot(fixture.library.path())?
        .resources
        .iter()
        .map(|resource| {
            (
                resource.slug.to_string(),
                resource
                    .sources
                    .iter()
                    .map(|source| source.status)
                    .collect::<Vec<_>>(),
            )
        })
        .collect::<std::collections::BTreeMap<_, _>>();
    assert_eq!(
        statuses,
        std::collections::BTreeMap::from([
            (
                "pr-review".to_owned(),
                vec![SourceStatus::InSync, SourceStatus::InSync]
            ),
            (
                "socratic-reasoning".to_owned(),
                vec![SourceStatus::InSync, SourceStatus::InSync]
            ),
        ]),
        "both copies stay tracked where they are"
    );
    Ok(())
}

/// The names of the entries directly in `folder`, sorted.
#[cfg(unix)]
fn tree_names(folder: &Path) -> std::io::Result<Vec<String>> {
    let mut names = fs::read_dir(folder)?
        .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
        .collect::<std::io::Result<Vec<_>>>()?;
    names.sort();
    Ok(names)
}

/// The manifest Kitling writes into its plugin folder named `name`.
fn kitling_manifest(name: &str) -> String {
    format!(
        "{{\n  \"name\": \"{name}\",\n  \"version\": \"1.0.0\",\n  \"description\": \"Your Kitling library. Kitling writes this folder; edit its skills in Kitling.\"\n}}\n"
    )
}

/// A plugin folder Kitling wrote under a former plugin name (`moonpay`, before the name went
/// back to `kitling`) is Kitling's own: a fresh Library merges it into the active plugin and
/// retires it, so Claude Code never loads `moonpay:pr-review` beside `kitling:pr-review`.
#[test]
fn a_former_kitling_plugin_folder_merges_into_the_active_one() -> Result<(), Box<dyn Error>> {
    let fixture = MoveFixture::adopted_at(".claude/skills/moonpay/skills/pr-review", |home| {
        let manifest = home.join(".claude/skills/moonpay/.claude-plugin");
        fs::create_dir_all(&manifest)?;
        fs::write(manifest.join("plugin.json"), kitling_manifest("moonpay"))
    })?;
    fixture.install_into_plugin()?;
    fixture.refresh()?;

    assert!(
        fixture.plugin_copy().is_file(),
        "the active plugin has the skill"
    );
    assert!(
        !fixture.own_copy().exists(),
        "Claude Code loads the skill once"
    );
    assert!(
        !fixture.home.path().join(".claude/skills/moonpay").exists(),
        "the former plugin folder is retired"
    );
    let snapshot = load_test_snapshot(fixture.library.path())?;
    assert_eq!(
        snapshot.resources.len(),
        1,
        "the Library keeps the skill once"
    );
    Ok(())
}

/// The state a test run left: the active plugin and a former one both hold the same skill
/// before a fresh Library opens. The Library holds it once and the former folder goes.
#[test]
fn a_former_plugin_folder_beside_an_identical_active_copy_merges() -> Result<(), Box<dyn Error>> {
    let fixture = MoveFixture::adopted_at(".claude/skills/moonpay/skills/pr-review", |home| {
        let manifest = home.join(".claude/skills/moonpay/.claude-plugin");
        fs::create_dir_all(&manifest)?;
        fs::write(manifest.join("plugin.json"), kitling_manifest("moonpay"))?;
        let active = home.join(".claude/skills/kitling");
        fs::create_dir_all(active.join(".claude-plugin"))?;
        fs::write(
            active.join(".claude-plugin/plugin.json"),
            kitling_manifest("kitling"),
        )?;
        fs::create_dir_all(active.join("skills/pr-review"))?;
        fs::write(active.join("skills/pr-review/SKILL.md"), SKILL)
    })?;
    let snapshot = load_test_snapshot(fixture.library.path())?;
    assert_eq!(snapshot.resources.len(), 1, "one skill, adopted once");
    fixture.install_into_plugin()?;
    fixture.refresh()?;

    assert!(
        fixture.plugin_copy().is_file(),
        "the active plugin has the skill"
    );
    assert!(
        !fixture.own_copy().exists(),
        "Claude Code loads the skill once"
    );
    assert!(
        !fixture.home.path().join(".claude/skills/moonpay").exists(),
        "the former plugin folder is retired"
    );
    Ok(())
}

impl MoveFixture {
    fn claude_target(&self) -> Result<String, Box<dyn Error>> {
        let mut snapshot = load_test_snapshot(self.library.path())?;
        apply_harness_inventory(&mut snapshot, &self.environment);
        Ok(snapshot
            .targets
            .iter()
            .find(|target| target.harness == HarnessId::ClaudeCode && target.scope == Scope::User)
            .ok_or("no Claude Code target")?
            .id
            .to_string())
    }

    fn own_copy_targets(&self) -> Result<Vec<String>, Box<dyn Error>> {
        let mut snapshot = load_test_snapshot(self.library.path())?;
        apply_harness_inventory(&mut snapshot, &self.environment);
        let resource = snapshot.resources.first().ok_or("the skill is gone")?;
        let backend = SqliteLibraryBackend::with_harness_configuration(
            self.library.path(),
            self.environment.clone(),
            HarnessConfiguration::new(true, [HarnessId::ClaudeCode]),
        );
        Ok(backend.own_copy_targets(resource, &snapshot.projects, &snapshot.targets))
    }
}

/// The skills Claude syncs from claude.ai, in the folder it manages.
const SYNCED: &str = ".claude/skills/synced/org_user";

/// Writes Claude's synced folder: `names` as skills, with the manifest and round marker
/// Claude keeps beside them.
fn write_synced(home: &Path, names: &[&str]) -> std::io::Result<()> {
    let synced = home.join(SYNCED);
    for name in names {
        fs::create_dir_all(synced.join(name))?;
        fs::write(
            synced.join(name).join("SKILL.md"),
            format!("---\nname: {name}\ndescription: Synced {name}\n---\n\n# {name}\n"),
        )?;
    }
    fs::write(synced.join("manifest.json"), format!("{names:?}"))?;
    fs::write(synced.join(".last-complete-round"), "7")
}

/// Every file below `folder` with its bytes, by path relative to it.
fn tree_bytes(folder: &Path) -> std::io::Result<std::collections::BTreeMap<PathBuf, Vec<u8>>> {
    let mut files = std::collections::BTreeMap::new();
    let mut pending = vec![folder.to_path_buf()];
    while let Some(current) = pending.pop() {
        for entry in fs::read_dir(&current)? {
            let path = entry?.path();
            if path.is_dir() {
                pending.push(path);
            } else {
                let relative = path.strip_prefix(folder).unwrap_or(&path).to_path_buf();
                files.insert(relative, fs::read(&path)?);
            }
        }
    }
    Ok(files)
}

impl MoveFixture {
    /// Adopts the synced skill `name` as a Library from before the fix did: discovery no longer
    /// reads Claude's synced folder, so its copy is read from a scratch folder and its sources
    /// are pointed at the synced one, for Claude Code and for Cursor (which reads `~/.claude`).
    fn adopt_synced_as_before(&self, name: &str) -> Result<(), Box<dyn Error>> {
        let home = self.home.path();
        let scratch = format!(".claude/skills/{name}-scratch");
        let synced = format!("{SYNCED}/{name}");
        fs::create_dir_all(home.join(&scratch))?;
        fs::copy(
            home.join(&synced).join("SKILL.md"),
            home.join(&scratch).join("SKILL.md"),
        )?;
        let mut candidates =
            harnesses::discovery::discover_native_resources(&self.environment, &[])?
                .candidates
                .into_iter()
                .filter(|candidate| {
                    candidate
                        .item
                        .locations
                        .iter()
                        .any(|location| location.logical_path.ends_with(&scratch))
                })
                .collect::<Vec<_>>();
        if candidates.is_empty() {
            return Err("the scratch copy was not discovered".into());
        }
        for location in candidates
            .iter_mut()
            .flat_map(|candidate| candidate.item.locations.iter_mut())
        {
            location.logical_path = location.logical_path.replace(&scratch, &synced);
            location.real_path = location.real_path.replace(&scratch, &synced);
        }
        fs::remove_dir_all(home.join(&scratch))?;
        self.coordinator.execute(LibraryCommand::Mutate {
            generation: self.coordinator.current_generation()?,
            mutation: LibraryMutation::AdoptNativeResources {
                candidates: candidates.into_boxed_slice(),
            },
        })?;
        Ok(())
    }

    /// Observes every harness's folders, as the desktop does after a change on disk.
    fn observe(&self) -> Result<(), Box<dyn Error>> {
        self.coordinator.execute(LibraryCommand::ObserveSources {
            generation: self.coordinator.current_generation()?,
            request: SourceRefreshRequest::full_scan(),
        })?;
        Ok(())
    }

    fn attention_count(&self) -> Result<usize, Box<dyn Error>> {
        Ok(LibraryStore::open(self.library.path())?
            .read_model(&AwaitedDelivery::Nothing)?
            .attention_count)
    }
}

/// Claude manages `~/.claude/skills/synced` (its manifest lists what it synced). Kitling never
/// adopts it now; a Library that adopted it earlier still never moves, removes, or writes into
/// it, and a synced skill Claude drops is forgotten rather than flagged.
#[test]
fn synced_skills_are_never_moved_or_removed() -> Result<(), Box<dyn Error>> {
    let fixture = MoveFixture::adopted_at(".claude/skills/pr-review", |home| {
        write_synced(home, &["pdf", "xlsx"])
    })?;
    let synced = fixture.home.path().join(SYNCED);
    let before = tree_bytes(&synced)?;
    let snapshot = load_test_snapshot(fixture.library.path())?;
    assert_eq!(
        snapshot
            .resources
            .iter()
            .map(|resource| resource.slug.to_string())
            .collect::<Vec<_>>(),
        ["pr-review"],
        "synced skills are not adopted"
    );
    fixture.adopt_synced_as_before("pdf")?;
    fixture.adopt_synced_as_before("xlsx")?;

    fixture.install_into_plugin()?;
    fixture.refresh()?;
    fixture.observe()?;

    assert_eq!(
        tree_bytes(&synced)?,
        before,
        "Claude's synced folder changed"
    );
    assert_eq!(fixture.attention_count()?, 0);

    // Claude stops syncing xlsx and rewrites its manifest.
    fs::remove_dir_all(synced.join("xlsx"))?;
    fs::write(synced.join("manifest.json"), "[\"pdf\"]")?;
    let before = tree_bytes(&synced)?;
    fixture.observe()?;
    fixture.refresh()?;

    assert_eq!(
        tree_bytes(&synced)?,
        before,
        "Claude's synced folder changed"
    );
    assert_eq!(
        fixture.attention_count()?,
        0,
        "a dropped synced skill is not flagged"
    );
    let snapshot = load_test_snapshot(fixture.library.path())?;
    let synced_sources = snapshot
        .resources
        .iter()
        .flat_map(|resource| &resource.sources)
        .filter(|source| source.logical_path.contains("/skills/synced/"))
        .map(|source| {
            (
                source
                    .logical_path
                    .rsplit('/')
                    .next()
                    .unwrap_or("")
                    .to_owned(),
                source.status,
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        synced_sources,
        [
            ("pdf".to_owned(), SourceStatus::InSync),
            ("pdf".to_owned(), SourceStatus::InSync)
        ],
        "pdf stays tracked, read-only, for Claude Code and Cursor; xlsx is forgotten"
    );
    Ok(())
}
