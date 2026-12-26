//! Copies an earlier Kitling left in a plugin folder of its own, and the person's folders beside
//! them, which never move.

use super::*;
use engine::commands::{CommandResult, LibraryCommand};

const SKILL: &str = "---\nname: pr-review\ndescription: Review a diff\n---\n\n# Review\n";

struct FormerFixture {
    library: tempfile::TempDir,
    home: tempfile::TempDir,
    own: &'static str,
    environment: HarnessEnvironment,
    coordinator: LibraryCoordinator<SqliteLibraryBackend>,
}

impl FormerFixture {
    fn adopted() -> Result<Self, Box<dyn Error>> {
        Self::adopted_at(".claude/skills/pr-review", |_| Ok(()))
    }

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
        let environment = installed_home_environment(home.path());
        let coordinator = test_coordinator(
            SqliteLibraryBackend::with_harness_configuration(
                library.path(),
                environment.clone(),
                HarnessConfiguration::new(true, [HarnessId::ClaudeCode]),
            )
            .with_trash_folder(home.path().join("Trash")),
        );
        let scan = harnesses::discovery::discover_native_resources(&environment, &[])?;
        coordinator.mutate(LibraryMutation::AdoptNativeResources {
            candidates: scan.candidates.into_boxed_slice(),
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

    fn plain_copy(&self) -> PathBuf {
        self.home.path().join(".claude/skills/pr-review/SKILL.md")
    }

    fn install_all(&self) -> Result<(), Box<dyn Error>> {
        let mut snapshot = load_test_snapshot(self.library.path())?;
        apply_harness_inventory(&mut snapshot, &self.environment);
        if snapshot.resources.is_empty() {
            return Err("the skill was not adopted".into());
        }
        for resource in &snapshot.resources {
            self.install_resource(&snapshot, resource)?;
        }
        Ok(())
    }

    fn install_resource(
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
        self.coordinator.mutate(LibraryMutation::Install {
            plan: Box::new(plan.into_plan()),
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

#[test]
fn a_folder_of_the_persons_is_the_copy_and_never_moves() -> Result<(), Box<dyn Error>> {
    let fixture = FormerFixture::adopted()?;
    fixture.refresh()?;
    fixture.install_all()?;
    fixture.refresh()?;

    assert_eq!(fs::read_to_string(fixture.own_copy())?, SKILL);
    let snapshot = load_test_snapshot(fixture.library.path())?;
    assert_eq!(snapshot.resources.len(), 1, "the Library keeps the skill");
    assert!(
        snapshot.resources[0].sources.iter().all(|source| {
            source.delivered_bundle_digest.as_deref()
                == Some(snapshot.resources[0].bundle_digest.as_str())
        }),
        "delivered where it was found: {:?}",
        snapshot.resources[0].sources
    );
    Ok(())
}

/// A folder of theirs named `kitling`, with skills inside, is no plugin of Kitling's.
#[test]
fn a_persons_folder_called_kitling_is_never_taken_for_kitlings_plugin() -> Result<(), Box<dyn Error>>
{
    let fixture = FormerFixture::adopted_at(".claude/skills/kitling", |home| {
        let nested = home.join(".claude/skills/kitling/skills/pr-review");
        fs::create_dir_all(&nested)?;
        fs::write(nested.join("SKILL.md"), SKILL)
    })?;
    let folder = fixture.home.path().join(".claude/skills/kitling");
    let before = tree_bytes(&folder)?;
    fixture.install_all()?;
    fixture.refresh()?;
    fixture.refresh()?;
    assert_eq!(tree_bytes(&folder)?, before);
    Ok(())
}

fn kitling_manifest(name: &str) -> String {
    format!(
        "{{\n  \"name\": \"{name}\",\n  \"version\": \"1.0.0\",\n  \"description\": \"Your Kitling library. Kitling writes this folder; edit its skills in Kitling.\"\n}}\n"
    )
}

#[test]
fn an_adopted_copy_in_a_former_plugin_folder_leaves_once_the_plain_one_is_there()
-> Result<(), Box<dyn Error>> {
    let fixture = FormerFixture::adopted_at(".claude/skills/moonpay/skills/pr-review", |home| {
        let manifest = home.join(".claude/skills/moonpay/.claude-plugin");
        fs::create_dir_all(&manifest)?;
        fs::write(manifest.join("plugin.json"), kitling_manifest("moonpay"))
    })?;
    fixture.install_all()?;
    fixture.refresh()?;

    assert!(
        fixture.plain_copy().is_file(),
        "Claude Code has the skill by its own name"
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

#[test]
fn copies_in_two_former_plugin_folders_leave_one_plain_copy() -> Result<(), Box<dyn Error>> {
    let fixture = FormerFixture::adopted_at(".claude/skills/moonpay/skills/pr-review", |home| {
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
    fixture.install_all()?;
    fixture.refresh()?;

    assert!(
        fixture.plain_copy().is_file(),
        "Claude Code has the skill by its own name"
    );
    assert!(
        !fixture.own_copy().exists(),
        "Claude Code loads the skill once"
    );
    for former in ["moonpay", "kitling"] {
        assert!(
            !fixture
                .home
                .path()
                .join(".claude/skills")
                .join(former)
                .exists(),
            "the former plugin folder {former} is retired"
        );
    }
    Ok(())
}

/// An edited copy in the former folder stays, whatever else is delivered.
#[test]
fn an_edited_adopted_copy_in_a_former_plugin_folder_stays() -> Result<(), Box<dyn Error>> {
    let fixture = FormerFixture::adopted_at(".claude/skills/moonpay/skills/pr-review", |home| {
        let manifest = home.join(".claude/skills/moonpay/.claude-plugin");
        fs::create_dir_all(&manifest)?;
        fs::write(manifest.join("plugin.json"), kitling_manifest("moonpay"))
    })?;
    let edited = skill_md("pr-review", "Review a diff", "Mine");
    fs::write(fixture.own_copy(), &edited)?;
    fixture.install_all()?;
    fixture.refresh()?;
    fixture.refresh()?;
    assert_eq!(fs::read_to_string(fixture.own_copy())?, edited);
    assert!(fixture.plain_copy().is_file());
    Ok(())
}

const SYNCED: &str = ".claude/skills/synced/org_user";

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

impl FormerFixture {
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
        self.coordinator
            .mutate(LibraryMutation::AdoptNativeResources {
                candidates: candidates.into_boxed_slice(),
            })?;
        Ok(())
    }

    fn observe(&self) -> Result<(), Box<dyn Error>> {
        self.coordinator.observe_sources()?;
        Ok(())
    }

    fn attention_count(&self) -> Result<usize, Box<dyn Error>> {
        Ok(LibraryStore::open(self.library.path())?
            .read_model(&AwaitedDelivery::Nothing, None)?
            .attention_count)
    }
}

#[test]
fn synced_skills_are_never_moved_or_removed() -> Result<(), Box<dyn Error>> {
    let fixture = FormerFixture::adopted_at(".claude/skills/pr-review", |home| {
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

    fixture.install_all()?;
    fixture.refresh()?;
    fixture.observe()?;

    assert_eq!(
        tree_bytes(&synced)?,
        before,
        "Claude's synced folder changed"
    );
    assert_eq!(fixture.attention_count()?, 0);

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

#[test]
fn replacing_the_persons_folder_saves_a_second_one_that_has_the_delivered_name()
-> Result<(), Box<dyn Error>> {
    let fixture = FormerFixture::adopted_at(".claude/skills/old-name", |_| Ok(()))?;
    let own = SKILL.replace("# Review", "# My review");
    let second = SKILL.replace("# Review", "# Another review");
    fs::write(fixture.own_copy(), &own)?;
    fs::create_dir_all(fixture.home.path().join(".claude/skills/pr-review"))?;
    fs::write(fixture.plain_copy(), &second)?;
    fixture.refresh()?;
    let mut snapshot = load_test_snapshot(fixture.library.path())?;
    apply_harness_inventory(&mut snapshot, &fixture.environment);
    let target = snapshot
        .targets
        .iter()
        .find(|target| target.harness == HarnessId::ClaudeCode && target.scope == Scope::User)
        .ok_or("no Claude Code target")?;
    let resource_id =
        storage::test_support::test_id::<ResourceId>(snapshot.resources[0].id.clone());
    fixture.coordinator.mutate(LibraryMutation::SyncCopies {
        resource_id: resource_id.clone(),
        target_ids: vec![target.id.to_string()],
    })?;

    assert_eq!(fs::read_to_string(fixture.plain_copy())?, SKILL);
    assert!(!fixture.own_copy().exists(), "it went to the Trash");
    let store = LibraryStore::open(fixture.library.path())?;
    for text in [&own, &second] {
        assert!(
            store.revision_holds_file(
                &resource_id,
                &harnesses::fingerprint::sha256(text.as_bytes())
            )?,
            "kept in Version history: {text}"
        );
    }
    Ok(())
}
