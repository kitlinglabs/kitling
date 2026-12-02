//! Plugin records read from fixture harness homes (never the real `~/.claude` or `~/.codex`).

use super::*;
use domain::identifiers::TargetId;
use domain::installation::{HarnessTarget, ResourceInstallRoots};
use domain::resource::{ResourceKind, Scope};
use engine::plugin_provision::{PluginInventory, UpstreamPlugin, plugin_targets};
use std::os::unix::fs::symlink;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const SKILL: &str = "---\nname: release-notes\ndescription: Write release notes\n---\n\n# Notes\n";

struct Fixture {
    _dir: tempfile::TempDir,
    home: PathBuf,
    environment: HarnessEnvironment,
}

impl Fixture {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let home = dir.path().canonicalize()?.join("home");
        fs::create_dir_all(home.join(".claude"))?;
        fs::create_dir_all(home.join(".codex"))?;
        let environment =
            HarnessEnvironment::for_home(&home).with_managed_root(home.join("managed"));
        Ok(Self {
            _dir: dir,
            home,
            environment,
        })
    }

    fn claude(&self, relative: &str) -> PathBuf {
        self.home.join(".claude").join(relative)
    }

    /// The Claude Code cache folder of `acme-tools@acme` version 1.0.0, holding one skill.
    fn plugin(&self, skill: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
        let folder = self.claude("plugins/cache/acme/acme-tools/1.0.0");
        write(&folder.join("skills/release-notes/SKILL.md"), skill)?;
        write(
            &folder.join(".claude-plugin/plugin.json"),
            "{\"name\":\"acme-tools\"}",
        )?;
        Ok(folder)
    }

    fn records(&self, records: &str) -> TestResult {
        write(&self.claude("plugins/installed_plugins.json"), records)
    }

    fn install(&self, install_path: &Path, scope: &str, project: Option<&Path>) -> TestResult {
        let project = project.map_or_else(String::new, |project| {
            format!(", \"projectPath\": {:?}", project.display().to_string())
        });
        self.records(&format!(
            "{{\"version\": 2, \"plugins\": {{\"acme-tools@acme\": [{{\"scope\": {scope:?}, \
             \"installPath\": {:?}, \"version\": \"1.0.0\"{project}}}]}}}}",
            install_path.display().to_string()
        ))
    }

    /// A first observation of both harnesses: what it read and the inventory it found.
    fn observe(&self, projects: &[Project]) -> (PluginReadState, PluginInventory) {
        let read = read_plugins(
            &self.environment,
            &[HarnessId::ClaudeCode, HarnessId::Codex],
            projects,
            None,
        )
        .unwrap_or_else(|| panic!("a first observation always reads"));
        (read.state, PluginInventory::Observed(read.plugins))
    }

    /// The managed settings folder this fixture reads instead of the system one.
    fn managed(&self) -> PathBuf {
        self.home.join("managed")
    }

    fn project(&self, name: &str) -> Result<Project, Box<dyn std::error::Error>> {
        let path = self.home.join(name);
        fs::create_dir_all(&path)?;
        Ok(Project {
            id: format!("project-{name}"),
            name: name.to_owned(),
            path: path.display().to_string(),
            resource_ids: Vec::new(),
        })
    }
}

fn write(path: &Path, text: &str) -> TestResult {
    fs::create_dir_all(path.parent().ok_or("no parent")?)?;
    fs::write(path, text)?;
    Ok(())
}

fn enable(settings: &Path, enabled: bool) -> TestResult {
    write(
        settings,
        &format!("{{\"enabledPlugins\": {{\"acme-tools@acme\": {enabled}}}}}"),
    )
}

fn digest_of(text: &str) -> Result<BundleDigest, Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let folder = dir.path().join("release-notes");
    fs::create_dir_all(&folder)?;
    fs::write(folder.join("SKILL.md"), text)?;
    Ok(crate::folder_import::read_folder(&folder)?.digest)
}

fn target(harness: HarnessId, project: Option<&Project>) -> HarnessTarget {
    let id = project.map_or_else(
        || format!("{}-user", harness.wire_value()),
        |project| format!("{}-{}", harness.wire_value(), project.id),
    );
    HarnessTarget {
        id: TargetId::try_new(id).unwrap_or_else(|error| panic!("{error}")),
        harness,
        scope: if project.is_some() {
            Scope::Project
        } else {
            Scope::User
        },
        label: "Target".to_owned(),
        root_path: "/nowhere".to_owned(),
        install_roots: ResourceInstallRoots::default(),
        project_id: project.map(|project| project.id.clone()),
        available: true,
    }
}

fn provided(
    inventory: &PluginInventory,
    digest: &BundleDigest,
    upstream: Option<&UpstreamPlugin>,
    targets: &[HarnessTarget],
    projects: &[Project],
) -> Vec<String> {
    plugin_targets(
        inventory,
        &[HarnessId::ClaudeCode, HarnessId::Codex],
        ResourceKind::Skill,
        digest,
        upstream,
        targets,
        projects,
    )
    .provided
    .into_iter()
    .map(|provided| provided.target_id)
    .collect()
}

fn is_empty(inventory: &PluginInventory) -> bool {
    inventory.members().is_empty()
}

#[test]
fn an_enabled_user_plugin_provides_its_skill_to_the_user_target() -> TestResult {
    let fixture = Fixture::new()?;
    let folder = fixture.plugin(SKILL)?;
    fixture.install(&folder, "user", None)?;
    enable(&fixture.claude("settings.json"), true)?;

    let (_, inventory) = fixture.observe(&[]);
    let [skill] = inventory.members() else {
        return Err(format!("expected one skill: {inventory:?}").into());
    };
    assert_eq!(skill.plugin, "acme-tools");
    assert_eq!(skill.path.as_deref(), Some("skills/release-notes"));
    assert!(skill.user);
    let targets = [
        target(HarnessId::ClaudeCode, None),
        target(HarnessId::Codex, None),
    ];
    assert_eq!(
        provided(&inventory, &digest_of(SKILL)?, None, &targets, &[]),
        ["claude-code-user"],
        "only the plugin's own harness is provided"
    );
    Ok(())
}

#[test]
fn a_disabled_or_unset_plugin_provides_nothing() -> TestResult {
    let fixture = Fixture::new()?;
    let folder = fixture.plugin(SKILL)?;
    fixture.install(&folder, "user", None)?;
    enable(&fixture.claude("settings.json"), false)?;
    assert!(is_empty(&fixture.observe(&[]).1), "disabled");

    write(&fixture.claude("settings.json"), "{}")?;
    assert!(is_empty(&fixture.observe(&[]).1), "no explicit enablement");
    Ok(())
}

#[test]
fn a_project_enablement_provides_only_that_projects_target() -> TestResult {
    let fixture = Fixture::new()?;
    let folder = fixture.plugin(SKILL)?;
    fixture.install(&folder, "user", None)?;
    let enabled = fixture.project("enabled")?;
    let other = fixture.project("other")?;
    enable(
        &Path::new(&enabled.path).join(".claude/settings.json"),
        true,
    )?;
    let projects = [enabled.clone(), other.clone()];

    let (_, inventory) = fixture.observe(&projects);
    let targets = [
        target(HarnessId::ClaudeCode, None),
        target(HarnessId::ClaudeCode, Some(&enabled)),
        target(HarnessId::ClaudeCode, Some(&other)),
    ];
    assert_eq!(
        provided(&inventory, &digest_of(SKILL)?, None, &targets, &projects),
        ["claude-code-project-enabled"]
    );
    Ok(())
}

#[test]
fn a_local_false_overrides_the_projects_true() -> TestResult {
    let fixture = Fixture::new()?;
    let folder = fixture.plugin(SKILL)?;
    fixture.install(&folder, "user", None)?;
    let project = fixture.project("app")?;
    enable(
        &Path::new(&project.path).join(".claude/settings.json"),
        true,
    )?;
    enable(
        &Path::new(&project.path).join(".claude/settings.local.json"),
        false,
    )?;
    assert!(is_empty(&fixture.observe(std::slice::from_ref(&project)).1));
    Ok(())
}

#[test]
fn an_unreadable_project_settings_file_provides_nothing_to_that_project() -> TestResult {
    let fixture = Fixture::new()?;
    let folder = fixture.plugin(SKILL)?;
    fixture.install(&folder, "user", None)?;
    let project = fixture.project("app")?;
    enable(
        &Path::new(&project.path).join(".claude/settings.json"),
        true,
    )?;
    // The local file may say false; Kitling cannot read it, so it decides nothing.
    let elsewhere = fixture.home.join("elsewhere.json");
    enable(&elsewhere, true)?;
    symlink(
        &elsewhere,
        Path::new(&project.path).join(".claude/settings.local.json"),
    )?;
    assert!(is_empty(&fixture.observe(std::slice::from_ref(&project)).1));
    Ok(())
}

#[test]
fn a_project_scope_install_covers_only_its_project() -> TestResult {
    let fixture = Fixture::new()?;
    let folder = fixture.plugin(SKILL)?;
    let installed = fixture.project("installed")?;
    let other = fixture.project("other")?;
    fixture.install(&folder, "project", Some(Path::new(&installed.path)))?;
    enable(&fixture.claude("settings.json"), true)?;
    for project in [&installed, &other] {
        enable(
            &Path::new(&project.path).join(".claude/settings.json"),
            true,
        )?;
    }
    let projects = [installed.clone(), other.clone()];

    let (_, inventory) = fixture.observe(&projects);
    let targets = [
        target(HarnessId::ClaudeCode, None),
        target(HarnessId::ClaudeCode, Some(&installed)),
        target(HarnessId::ClaudeCode, Some(&other)),
    ];
    assert_eq!(
        provided(&inventory, &digest_of(SKILL)?, None, &targets, &projects),
        ["claude-code-project-installed"],
        "a project install is not a user install, and covers no other Project"
    );
    Ok(())
}

#[test]
fn a_project_enabling_a_plugin_that_is_not_installed_changes_nothing() -> TestResult {
    let fixture = Fixture::new()?;
    // The cloned repository ships the plugin's files and enables it, but the user's own records
    // install nothing.
    fixture.plugin(SKILL)?;
    fixture.records("{\"version\": 2, \"plugins\": {}}")?;
    let project = fixture.project("clone")?;
    enable(
        &Path::new(&project.path).join(".claude/settings.json"),
        true,
    )?;
    let (_, inventory) = fixture.observe(std::slice::from_ref(&project));
    assert!(is_empty(&inventory), "{inventory:?}");

    // With no records file at all, nothing either.
    fs::remove_file(fixture.claude("plugins/installed_plugins.json"))?;
    assert!(is_empty(&fixture.observe(std::slice::from_ref(&project)).1));
    Ok(())
}

#[test]
fn a_same_name_skill_with_other_bytes_is_not_matched() -> TestResult {
    let fixture = Fixture::new()?;
    let folder = fixture.plugin(SKILL)?;
    fixture.install(&folder, "user", None)?;
    enable(&fixture.claude("settings.json"), true)?;
    let project = fixture.project("app")?;
    enable(
        &Path::new(&project.path).join(".claude/settings.json"),
        true,
    )?;

    let (_, inventory) = fixture.observe(std::slice::from_ref(&project));
    assert!(!is_empty(&inventory));
    let mine = digest_of(&SKILL.replace("# Notes", "# My own notes"))?;
    let targets = [
        target(HarnessId::ClaudeCode, None),
        target(HarnessId::ClaudeCode, Some(&project)),
    ];
    assert!(
        provided(
            &inventory,
            &mine,
            None,
            &targets,
            std::slice::from_ref(&project)
        )
        .is_empty()
    );
    Ok(())
}

#[test]
fn the_plugin_a_resource_follows_is_matched_by_its_repository_and_member() -> TestResult {
    let fixture = Fixture::new()?;
    let folder = fixture.plugin(SKILL)?;
    fixture.install(&folder, "user", None)?;
    enable(&fixture.claude("settings.json"), true)?;
    write(
        &fixture.claude("plugins/known_marketplaces.json"),
        "{\"acme\": {\"source\": {\"source\": \"github\", \"repo\": \"acme/marketplace\"}, \
         \"installLocation\": \"/x\"}}",
    )?;
    let project = fixture.project("app")?;
    enable(
        &Path::new(&project.path).join(".claude/settings.json"),
        true,
    )?;
    let (_, inventory) = fixture.observe(std::slice::from_ref(&project));
    // The user changed their copy, so the bytes differ; the source still names this plugin.
    let edited = digest_of("# Edited\n")?;
    let follows = |repository: &str, member_path: Option<&str>| UpstreamPlugin {
        repository: repository.to_owned(),
        plugin: "acme-tools".to_owned(),
        member_path: member_path.map(str::to_owned),
    };
    let targets = [
        target(HarnessId::ClaudeCode, None),
        target(HarnessId::ClaudeCode, Some(&project)),
    ];
    let projects = std::slice::from_ref(&project);
    assert_eq!(
        provided(
            &inventory,
            &edited,
            Some(&follows(
                "github.com/acme/marketplace",
                Some("skills/release-notes")
            )),
            &targets,
            projects
        ),
        ["claude-code-user"],
        "a project Target needs the same bytes"
    );
    for upstream in [
        follows(
            "github.com/mallory/marketplace",
            Some("skills/release-notes"),
        ),
        follows("github.com/acme/marketplace", Some("skills/other")),
    ] {
        assert!(provided(&inventory, &edited, Some(&upstream), &targets, projects).is_empty());
    }
    Ok(())
}

#[test]
fn an_unreadable_record_format_changes_nothing() -> TestResult {
    let fixture = Fixture::new()?;
    let folder = fixture.plugin(SKILL)?;
    enable(&fixture.claude("settings.json"), true)?;
    let record = format!(
        "\"acme-tools@acme\": [{{\"scope\": \"user\", \"installPath\": {:?}}}]",
        folder.display().to_string()
    );
    for records in [
        format!("{{\"version\": 3, \"plugins\": {{{record}}}}}"),
        format!("{{\"plugins\": {{{record}}}}}"),
        format!("[{{{record}}}]"),
        "not json".to_owned(),
        format!(
            "{{\"version\": 2, \"plugins\": {{{record}}}, \"padding\": \"{}\"}}",
            "x".repeat(usize::try_from(MAX_RECORD_BYTES)?)
        ),
    ] {
        fixture.records(&records)?;
        assert!(
            is_empty(&fixture.observe(&[]).1),
            "{}",
            &records[..40.min(records.len())]
        );
    }

    // A records file that is a symlink is not followed.
    let elsewhere = fixture.home.join("records.json");
    write(
        &elsewhere,
        &format!("{{\"version\": 2, \"plugins\": {{{record}}}}}"),
    )?;
    fs::remove_file(fixture.claude("plugins/installed_plugins.json"))?;
    symlink(&elsewhere, fixture.claude("plugins/installed_plugins.json"))?;
    assert!(is_empty(&fixture.observe(&[]).1));
    Ok(())
}

#[test]
fn a_record_path_outside_the_cache_or_through_a_symlink_is_ignored() -> TestResult {
    let fixture = Fixture::new()?;
    enable(&fixture.claude("settings.json"), true)?;

    // A plugin folder outside the cache.
    let outside = fixture.home.join("outside/acme-tools");
    write(&outside.join("skills/release-notes/SKILL.md"), SKILL)?;
    fixture.install(&outside, "user", None)?;
    assert!(is_empty(&fixture.observe(&[]).1), "outside the cache");

    // Escaping the cache with `..`.
    let escaping = fixture.claude("plugins/cache/acme/../../../outside/acme-tools");
    fixture.install(&escaping, "user", None)?;
    assert!(is_empty(&fixture.observe(&[]).1), "escapes with ..");

    // A folder inside the cache that is a symlink to the outside folder.
    let linked = fixture.claude("plugins/cache/acme/acme-tools");
    fs::create_dir_all(linked.parent().ok_or("no parent")?)?;
    symlink(&outside, &linked)?;
    fixture.install(&linked, "user", None)?;
    assert!(
        is_empty(&fixture.observe(&[]).1),
        "through a symlinked folder"
    );

    // A real plugin folder whose skill folder is a symlink, or holds a symlinked file.
    fs::remove_file(&linked)?;
    let folder = fixture.plugin(SKILL)?;
    fixture.install(&folder, "user", None)?;
    assert_eq!(
        fixture.observe(&[]).1.members().len(),
        1,
        "the real folder is read"
    );
    fs::remove_file(folder.join("skills/release-notes/SKILL.md"))?;
    symlink(
        outside.join("skills/release-notes/SKILL.md"),
        folder.join("skills/release-notes/SKILL.md"),
    )?;
    assert!(is_empty(&fixture.observe(&[]).1), "a symlinked SKILL.md");
    fs::remove_dir_all(folder.join("skills/release-notes"))?;
    symlink(
        outside.join("skills/release-notes"),
        folder.join("skills/release-notes"),
    )?;
    assert!(
        is_empty(&fixture.observe(&[]).1),
        "a symlinked skill folder"
    );
    Ok(())
}

#[test]
fn an_unchanged_observation_reads_nothing() -> TestResult {
    let fixture = Fixture::new()?;
    let folder = fixture.plugin(SKILL)?;
    fixture.install(&folder, "user", None)?;
    enable(&fixture.claude("settings.json"), true)?;
    let active = [HarnessId::ClaudeCode];
    let first = read_plugins(&fixture.environment, &active, &[], None).ok_or("first read")?;
    assert_eq!(first.plugins.members.len(), 1);
    plugin_file_reads::reset();
    assert!(read_plugins(&fixture.environment, &active, &[], Some(&first.state)).is_none());
    assert_eq!(plugin_file_reads::take(), 0, "only stamps were compared");

    enable(&fixture.claude("settings.json"), false)?;
    let changed = read_plugins(&fixture.environment, &active, &[], Some(&first.state))
        .ok_or("a changed record is read")?;
    assert!(changed.plugins.members.is_empty());
    Ok(())
}

fn codex_plugin(fixture: &Fixture, version: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let folder = fixture
        .home
        .join(".codex/plugins/cache/acme/acme-tools")
        .join(version);
    write(&folder.join("skills/release-notes/SKILL.md"), SKILL)?;
    Ok(folder)
}

#[test]
fn codex_counts_one_cached_version_with_an_explicit_enablement() -> TestResult {
    let fixture = Fixture::new()?;
    codex_plugin(&fixture, "1.0.0")?;
    let config = fixture.home.join(".codex/config.toml");
    let targets = [target(HarnessId::Codex, None)];
    let digest = digest_of(SKILL)?;

    assert!(is_empty(&fixture.observe(&[]).1), "no explicit enablement");
    write(&config, "[plugins._default]\nenabled = true\n")?;
    assert!(
        is_empty(&fixture.observe(&[]).1),
        "the default is not known to Kitling"
    );

    write(&config, "[plugins.\"acme-tools@acme\"]\nenabled = true\n")?;
    assert_eq!(
        provided(&fixture.observe(&[]).1, &digest, None, &targets, &[]),
        ["codex-user"]
    );

    // Two cached versions holding the same bytes still provide it; once they differ, Kitling
    // cannot know which one Codex loads.
    codex_plugin(&fixture, "2.0.0")?;
    assert_eq!(
        provided(&fixture.observe(&[]).1, &digest, None, &targets, &[]),
        ["codex-user"],
        "every cached version holds the same skill"
    );
    write(
        &fixture
            .home
            .join(".codex/plugins/cache/acme/acme-tools/2.0.0/skills/release-notes/SKILL.md"),
        &SKILL.replace("# Notes", "# Notes v2"),
    )?;
    assert!(
        is_empty(&fixture.observe(&[]).1),
        "versions that differ are ambiguous"
    );
    Ok(())
}

/// Fixture: `acme-tools@acme` installed for the user and enabled in the user settings.
fn enabled_user_plugin(fixture: &Fixture) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let folder = fixture.plugin(SKILL)?;
    fixture.install(&folder, "user", None)?;
    enable(&fixture.claude("settings.json"), true)?;
    Ok(folder)
}

#[test]
fn a_managed_false_turns_the_plugin_off_over_a_user_true() -> TestResult {
    let fixture = Fixture::new()?;
    enabled_user_plugin(&fixture)?;
    assert!(!is_empty(&fixture.observe(&[]).1));

    enable(&fixture.managed().join("managed-settings.json"), false)?;
    assert!(is_empty(&fixture.observe(&[]).1), "managed-settings.json");

    // A drop-in later in name order wins over the file and earlier drop-ins.
    enable(&fixture.managed().join("managed-settings.json"), true)?;
    enable(
        &fixture.managed().join("managed-settings.d/10-on.json"),
        true,
    )?;
    enable(
        &fixture.managed().join("managed-settings.d/20-off.json"),
        false,
    )?;
    assert!(is_empty(&fixture.observe(&[]).1), "the last drop-in");
    fs::remove_file(fixture.managed().join("managed-settings.d/20-off.json"))?;
    assert!(
        !is_empty(&fixture.observe(&[]).1),
        "a managed true adds nothing and takes nothing away"
    );
    Ok(())
}

#[test]
fn unreadable_managed_settings_provide_nothing() -> TestResult {
    let fixture = Fixture::new()?;
    enabled_user_plugin(&fixture)?;
    for (path, text) in [
        ("managed-settings.json", "not json".to_owned()),
        (
            "managed-settings.json",
            format!(
                "{{\"padding\": \"{}\"}}",
                "x".repeat(usize::try_from(MAX_RECORD_BYTES)?)
            ),
        ),
        ("managed-settings.d/10.json", "[]".to_owned()),
    ] {
        fs::remove_dir_all(fixture.managed()).ok();
        write(&fixture.managed().join(path), &text)?;
        assert!(is_empty(&fixture.observe(&[]).1), "{path}");
    }

    // A symlinked managed file, or a drop-in folder that is not a real folder.
    fs::remove_dir_all(fixture.managed())?;
    let elsewhere = fixture.home.join("elsewhere.json");
    enable(&elsewhere, true)?;
    fs::create_dir_all(fixture.managed())?;
    symlink(&elsewhere, fixture.managed().join("managed-settings.json"))?;
    assert!(
        is_empty(&fixture.observe(&[]).1),
        "a symlinked managed file"
    );
    fs::remove_file(fixture.managed().join("managed-settings.json"))?;
    write(
        &fixture.managed().join("managed-settings.d"),
        "not a folder",
    )?;
    assert!(
        is_empty(&fixture.observe(&[]).1),
        "a drop-in file, not folder"
    );
    Ok(())
}

#[test]
fn a_trusted_projects_false_or_unreadable_settings_keep_the_user_target() -> TestResult {
    let fixture = Fixture::new()?;
    enabled_user_plugin(&fixture)?;
    let project = fixture.project("app")?;
    let projects = std::slice::from_ref(&project);
    let user = [target(HarnessId::ClaudeCode, None)];
    let digest = digest_of(SKILL)?;
    assert_eq!(
        provided(&fixture.observe(projects).1, &digest, None, &user, projects),
        ["claude-code-user"]
    );

    // In that Project the harness does not load the plugin, so the user copy is still needed.
    enable(
        &Path::new(&project.path).join(".claude/settings.local.json"),
        false,
    )?;
    assert!(provided(&fixture.observe(projects).1, &digest, None, &user, projects).is_empty());

    // Settings Kitling cannot read might say false.
    write(
        &Path::new(&project.path).join(".claude/settings.local.json"),
        "not json",
    )?;
    assert!(provided(&fixture.observe(projects).1, &digest, None, &user, projects).is_empty());

    // A Project the caller does not pass (not trusted) decides nothing.
    assert_eq!(
        provided(&fixture.observe(&[]).1, &digest, None, &user, &[]),
        ["claude-code-user"]
    );
    Ok(())
}

#[test]
fn a_symlinked_project_settings_folder_or_plugin_cache_is_not_read() -> TestResult {
    let fixture = Fixture::new()?;
    let folder = enabled_user_plugin(&fixture)?;
    let project = fixture.project("app")?;
    let projects = std::slice::from_ref(&project);
    let digest = digest_of(SKILL)?;

    // The Project's `.claude` is a link to a folder that enables the plugin: unreadable, so it
    // enables nothing for the Project and keeps the user Target from counting.
    let elsewhere = fixture.home.join("elsewhere/.claude");
    enable(&elsewhere.join("settings.json"), true)?;
    symlink(&elsewhere, Path::new(&project.path).join(".claude"))?;
    let targets = [
        target(HarnessId::ClaudeCode, None),
        target(HarnessId::ClaudeCode, Some(&project)),
    ];
    assert!(
        provided(
            &fixture.observe(projects).1,
            &digest,
            None,
            &targets,
            projects
        )
        .is_empty()
    );

    // A plugin cache that is a link is never read through.
    let cache = fixture.claude("plugins/cache");
    let moved = fixture.home.join("moved-cache");
    fs::rename(&cache, &moved)?;
    symlink(&moved, &cache)?;
    fixture.install(&folder, "user", None)?;
    assert!(is_empty(&fixture.observe(&[]).1));
    Ok(())
}

#[test]
fn manifest_declared_and_root_skill_plugins_are_read_by_the_marketplace_layout() -> TestResult {
    let fixture = Fixture::new()?;
    enable(&fixture.claude("settings.json"), true)?;
    let folder = fixture.claude("plugins/cache/acme/acme-tools/1.0.0");
    write(&folder.join("extra/release-notes/SKILL.md"), SKILL)?;
    write(
        &folder.join(".claude-plugin/plugin.json"),
        "{\"name\":\"acme-tools\",\"skills\":\"./extra\"}",
    )?;
    fixture.install(&folder, "user", None)?;
    let (_, inventory) = fixture.observe(&[]);
    let paths = inventory
        .members()
        .iter()
        .map(|skill| skill.path.clone())
        .collect::<Vec<_>>();
    assert_eq!(paths, [Some("extra/release-notes".to_owned())]);
    let user = [target(HarnessId::ClaudeCode, None)];
    assert_eq!(
        provided(&inventory, &digest_of(SKILL)?, None, &user, &[]),
        ["claude-code-user"]
    );

    // A plugin that is one root SKILL.md: its manifest is not part of the skill.
    fs::remove_dir_all(&folder)?;
    write(&folder.join("SKILL.md"), SKILL)?;
    write(
        &folder.join(".claude-plugin/plugin.json"),
        "{\"name\":\"acme-tools\"}",
    )?;
    let (_, inventory) = fixture.observe(&[]);
    let [skill] = inventory.members() else {
        return Err(format!("expected the root skill: {inventory:?}").into());
    };
    assert_eq!(skill.path, None);
    assert_eq!(skill.digest, digest_of(SKILL)?);
    let follows = UpstreamPlugin {
        repository: "github.com/acme/marketplace".to_owned(),
        plugin: "acme-tools".to_owned(),
        member_path: None,
    };
    write(
        &fixture.claude("plugins/known_marketplaces.json"),
        "{\"acme\": {\"source\": {\"source\": \"github\", \"repo\": \"acme/marketplace\"}}}",
    )?;
    assert_eq!(
        provided(
            &fixture.observe(&[]).1,
            &digest_of("# Edited\n")?,
            Some(&follows),
            &user,
            &[]
        ),
        ["claude-code-user"],
        "the root member of the very plugin the Resource follows"
    );
    Ok(())
}

#[test]
fn an_in_place_edit_of_any_skill_file_is_digested_again() -> TestResult {
    let fixture = Fixture::new()?;
    let folder = enabled_user_plugin(&fixture)?;
    let active = [HarnessId::ClaudeCode];
    let observe = |previous: Option<&PluginReadState>| {
        read_plugins(&fixture.environment, &active, &[], previous)
    };
    let before = observe(None).ok_or("first read")?;

    // A file other than SKILL.md changes in place; no record, settings, or cache folder above
    // the version folder changes.
    write(&folder.join("skills/release-notes/reference.md"), "one")?;
    let added = observe(Some(&before.state)).ok_or("an added file is read")?;
    assert_ne!(
        before.plugins.members[0].digest,
        added.plugins.members[0].digest
    );
    write(&folder.join("skills/release-notes/reference.md"), "two")?;
    let edited = observe(Some(&added.state)).ok_or("an edited file is read")?;
    assert_ne!(
        edited.plugins.members[0].digest,
        added.plugins.members[0].digest
    );
    Ok(())
}

#[test]
fn watch_roots_name_records_settings_cache_and_managed_files_not_plugin_folders() -> TestResult {
    let fixture = Fixture::new()?;
    let folder = enabled_user_plugin(&fixture)?;
    let project = fixture.project("app")?;
    let roots = plugin_watch_roots(
        &fixture.environment,
        &[HarnessId::ClaudeCode],
        std::slice::from_ref(&project),
    );
    for expected in [
        fixture.claude("settings.json"),
        fixture.claude("plugins/installed_plugins.json"),
        fixture.claude("plugins/known_marketplaces.json"),
        fixture.claude("plugins/cache"),
        Path::new(&project.path).join(".claude/settings.json"),
        Path::new(&project.path).join(".claude/settings.local.json"),
        fixture.managed().join("managed-settings.json"),
        fixture.managed().join("managed-settings.d"),
    ] {
        assert!(roots.contains(&expected), "{}", expected.display());
    }
    assert!(!roots.iter().any(|root| root.starts_with(&folder)));
    Ok(())
}

#[test]
fn a_version_control_folder_does_not_void_a_plugin() -> TestResult {
    let fixture = Fixture::new()?;
    let folder = enabled_user_plugin(&fixture)?;
    write(&folder.join(".git/HEAD"), "ref: refs/heads/main\n")?;
    write(&folder.join(".git/config"), "[core]\n")?;
    write(
        &folder.join("skills/release-notes/.git"),
        "gitdir: ../../.git\n",
    )?;
    let (_, inventory) = fixture.observe(&[]);
    let [skill] = inventory.members() else {
        return Err(format!("expected one skill: {inventory:?}").into());
    };
    assert_eq!(
        skill.digest,
        digest_of(SKILL)?,
        "the .git entries are left out"
    );
    Ok(())
}

/// The digest an install of the member at `path` from the plugin `folder` keeps: the folder read
/// as a snapshot, then the member's files read for install, as a marketplace adoption does.
fn installed_digest(
    folder: &Path,
    path: &str,
    kind: ResourceKind,
) -> Result<BundleDigest, Box<dyn std::error::Error>> {
    let (files, _) = crate::folder_import::read_plugin_folder(folder)?;
    let snapshot =
        domain::upstream::UpstreamSnapshot::new(CommitId::parse(&"a".repeat(40))?, files)?;
    let path = UpstreamPath::parse(path)?;
    let files = crate::marketplace::plugin::member_files(&snapshot, Some(&path));
    let name = path.as_str().rsplit('/').next().ok_or("no name")?;
    Ok(crate::folder_import::read_upstream(kind, name, &files)?.digest)
}

/// An enabled Claude Code plugin's agents and commands are read beside its skills, each digested
/// as an install of that member would digest it; nothing but the members and the manifest is
/// read.
#[test]
fn agents_and_commands_are_read_with_the_digest_an_install_keeps() -> TestResult {
    let fixture = Fixture::new()?;
    let folder = enabled_user_plugin(&fixture)?;
    write(&folder.join("hooks/hooks.json"), "{}")?;
    write(&folder.join("docs/guide.md"), "# Guide\n")?;
    write(
        &folder.join("agents/reviewer.md"),
        "---\nname: reviewer\ndescription: Reviews code\n---\n\nReview it.\n",
    )?;
    write(
        &folder.join("commands/ship.md"),
        "---\ndescription: Ship it\n---\n\nShip the release.\n",
    )?;
    plugin_file_reads::reset();
    let (_, inventory) = fixture.observe(&[]);
    assert_eq!(
        plugin_file_reads::take(),
        4,
        "the manifest, SKILL.md, the agent, and the command; nothing else"
    );
    let members = inventory
        .members()
        .iter()
        .map(|member| (member.kind, member.path.as_deref(), member.digest.clone()))
        .collect::<Vec<_>>();
    assert_eq!(
        members,
        [
            (
                ResourceKind::Agent,
                Some("agents/reviewer.md"),
                installed_digest(&folder, "agents/reviewer.md", ResourceKind::Agent)?
            ),
            (
                ResourceKind::Command,
                Some("commands/ship.md"),
                installed_digest(&folder, "commands/ship.md", ResourceKind::Command)?
            ),
            (
                ResourceKind::Skill,
                Some("skills/release-notes"),
                installed_digest(&folder, "skills/release-notes", ResourceKind::Skill)?
            ),
        ]
    );
    let agent = installed_digest(&folder, "agents/reviewer.md", ResourceKind::Agent)?;
    let decide = |kind| {
        plugin_targets(
            &inventory,
            &plugin_harnesses_loading(kind),
            kind,
            &agent,
            None,
            &[
                target(HarnessId::ClaudeCode, None),
                target(HarnessId::Codex, None),
            ],
            &[],
        )
        .provided
        .into_iter()
        .map(|provided| provided.target_id)
        .collect::<Vec<_>>()
    };
    assert_eq!(decide(ResourceKind::Agent), ["claude-code-user"]);
    assert!(decide(ResourceKind::Command).is_empty(), "another kind");
    Ok(())
}

/// Codex loads only skills from a plugin, so its plugin's agents are never read and its Agent
/// Targets never wait for a plugin observation.
#[test]
fn codex_reads_only_the_skills_of_a_plugin() -> TestResult {
    let fixture = Fixture::new()?;
    let folder = codex_plugin(&fixture, "1.0.0")?;
    write(&folder.join("agents/reviewer.md"), "# Reviewer\n")?;
    write(
        &fixture.home.join(".codex/config.toml"),
        "[plugins.\"acme-tools@acme\"]\nenabled = true\n",
    )?;
    let (_, inventory) = fixture.observe(&[]);
    let kinds = inventory
        .members()
        .iter()
        .map(|member| (member.harness, member.kind))
        .collect::<Vec<_>>();
    assert_eq!(kinds, [(HarnessId::Codex, ResourceKind::Skill)]);
    assert_eq!(
        plugin_harnesses_loading(ResourceKind::Agent),
        [HarnessId::ClaudeCode]
    );
    assert_eq!(
        plugin_harnesses_loading(ResourceKind::Skill),
        [HarnessId::ClaudeCode, HarnessId::Codex]
    );
    assert!(plugin_harnesses_loading(ResourceKind::Instruction).is_empty());
    Ok(())
}

/// Claude Code writes `.in_use/<pid>` into a plugin's folder for each session and
/// `.orphaned_at` into a stale version: neither changes what an observation compares or reads.
#[test]
fn harness_markers_in_a_plugin_folder_change_nothing() -> TestResult {
    let fixture = Fixture::new()?;
    let folder = enabled_user_plugin(&fixture)?;
    let active = [HarnessId::ClaudeCode];
    let first = read_plugins(&fixture.environment, &active, &[], None).ok_or("first read")?;
    plugin_file_reads::reset();
    write(&folder.join(".in_use/4242"), "{\"pid\":4242}")?;
    assert!(
        read_plugins(&fixture.environment, &active, &[], Some(&first.state)).is_none(),
        "a session starting"
    );
    write(&folder.join(".in_use/4243"), "{\"pid\":4243}")?;
    fs::remove_file(folder.join(".in_use/4242"))?;
    assert!(
        read_plugins(&fixture.environment, &active, &[], Some(&first.state)).is_none(),
        "sessions coming and going"
    );
    fs::remove_dir_all(folder.join(".in_use"))?;
    write(&folder.join(".orphaned_at"), "1795210251199")?;
    assert!(
        read_plugins(&fixture.environment, &active, &[], Some(&first.state)).is_none(),
        "a stale version marked"
    );
    assert_eq!(plugin_file_reads::take(), 0, "only stamps were compared");

    // A plugin that is one root skill never takes the markers into the skill, and a marker
    // that is a link does not void it.
    fs::remove_dir_all(&folder)?;
    write(&folder.join("SKILL.md"), SKILL)?;
    write(&folder.join(".orphaned_at"), "1795210251199")?;
    fs::create_dir_all(folder.join(".in_use"))?;
    symlink(fixture.home.join("elsewhere"), folder.join(".in_use/4242"))?;
    let (_, inventory) = fixture.observe(&[]);
    let [skill] = inventory.members() else {
        return Err(format!("expected the root skill: {inventory:?}").into());
    };
    assert_eq!(skill.path, None);
    assert_eq!(skill.digest, digest_of(SKILL)?);
    Ok(())
}

/// What Claude Code records about an install comes along with each member: the commit and
/// version it installed, and its marketplace's clone only below `plugins/marketplaces`.
#[test]
fn claude_code_install_facts_are_read_and_a_clone_is_confined() -> TestResult {
    let fixture = Fixture::new()?;
    let folder = fixture.plugin(SKILL)?;
    enable(&fixture.claude("settings.json"), true)?;
    let commit = "f8c5e7a1dcb71b10cb74586224b5401f3de5db28";
    fixture.records(&format!(
        "{{\"version\": 2, \"plugins\": {{\"acme-tools@acme\": [{{\"scope\": \"user\", \
         \"installPath\": {:?}, \"version\": \"1.0.0\", \"gitCommitSha\": {commit:?}}}]}}}}",
        folder.display().to_string()
    ))?;
    let clone = fixture.claude("plugins/marketplaces/acme");
    fs::create_dir_all(&clone)?;
    let known = |location: &Path| {
        write(
            &fixture.claude("plugins/known_marketplaces.json"),
            &format!(
                "{{\"acme\": {{\"source\": {{\"source\": \"github\", \"repo\": \"acme/tools\"}}, \
                 \"installLocation\": {:?}}}}}",
                location.display().to_string()
            ),
        )
    };
    known(&clone)?;
    let (_, inventory) = fixture.observe(&[]);
    let [member] = inventory.members() else {
        return Err(format!("expected one member: {inventory:?}").into());
    };
    assert_eq!(member.commit, Some(CommitId::parse(commit)?));
    assert_eq!(member.version.as_deref(), Some("1.0.0"));
    assert_eq!(member.marketplace_clone.as_deref(), Some(clone.as_path()));
    assert_eq!(
        member.marketplace_repository.as_deref(),
        Some("github.com/acme/tools")
    );

    // A clone outside the marketplaces folder, or reached through a link, is not used.
    let outside = fixture.home.join("elsewhere/acme");
    fs::create_dir_all(&outside)?;
    known(&outside)?;
    assert_eq!(fixture.observe(&[]).1.members()[0].marketplace_clone, None);
    let linked = fixture.claude("plugins/marketplaces/linked");
    symlink(&outside, &linked)?;
    known(&linked)?;
    assert_eq!(fixture.observe(&[]).1.members()[0].marketplace_clone, None);
    known(&fixture.claude("plugins/marketplaces/../cache"))?;
    assert_eq!(fixture.observe(&[]).1.members()[0].marketplace_clone, None);
    Ok(())
}

/// An installed plugin that loads nowhere is reported apart from the members enabled plugins
/// provide, so a later pass can tell disabled from uninstalled.
#[test]
fn an_installed_plugin_that_loads_nowhere_is_reported_disabled() -> TestResult {
    let fixture = Fixture::new()?;
    let folder = fixture.plugin(SKILL)?;
    fixture.install(&folder, "user", None)?;
    let disabled = |inventory: &PluginInventory| {
        inventory
            .disabled()
            .iter()
            .map(|plugin| (plugin.harness, plugin.plugin.clone()))
            .collect::<Vec<_>>()
    };
    let claude = [(HarnessId::ClaudeCode, "acme-tools".to_owned())];

    let (_, inventory) = fixture.observe(&[]);
    assert!(is_empty(&inventory));
    assert_eq!(disabled(&inventory), claude, "no enablement at all");
    enable(&fixture.claude("settings.json"), false)?;
    assert_eq!(disabled(&fixture.observe(&[]).1), claude, "turned off");
    enable(&fixture.claude("settings.json"), true)?;
    let (_, inventory) = fixture.observe(&[]);
    assert!(!is_empty(&inventory));
    assert!(disabled(&inventory).is_empty());
    write(
        &fixture.managed().join("managed-settings.json"),
        "{\"enabledPlugins\": {\"acme-tools@acme\": false}}",
    )?;
    let (_, inventory) = fixture.observe(&[]);
    assert!(is_empty(&inventory));
    assert_eq!(disabled(&inventory), claude, "managed off");
    fs::remove_file(fixture.managed().join("managed-settings.json"))?;

    // Uninstalled: no record names it, so it is neither provided nor disabled.
    fixture.records("{\"version\": 2, \"plugins\": {}}")?;
    let (_, inventory) = fixture.observe(&[]);
    assert!(is_empty(&inventory));
    assert!(disabled(&inventory).is_empty());

    // Codex: a cached plugin no config enables.
    codex_plugin(&fixture, "1.0.0")?;
    assert_eq!(
        disabled(&fixture.observe(&[]).1),
        [(HarnessId::Codex, "acme-tools".to_owned())]
    );
    Ok(())
}

#[test]
fn a_plugin_over_the_bundle_limits_is_skipped_before_any_file_is_read() -> TestResult {
    let fixture = Fixture::new()?;
    let folder = enabled_user_plugin(&fixture)?;
    // A sparse file larger than one bundle file may be: nothing is written to disk.
    fs::create_dir_all(folder.join("assets"))?;
    fs::File::create(folder.join("assets/model.bin"))?
        .set_len(crate::bundle_entries::MAX_BUNDLE_FILE_BYTES + 1)?;
    plugin_file_reads::reset();
    let (_, inventory) = fixture.observe(&[]);
    assert!(is_empty(&inventory));
    assert_eq!(plugin_file_reads::take(), 0, "no plugin file was read");

    // A symlink anywhere in the plugin voids it the same way.
    fs::remove_dir_all(folder.join("assets"))?;
    symlink(fixture.home.join("elsewhere"), folder.join("link"))?;
    plugin_file_reads::reset();
    assert!(is_empty(&fixture.observe(&[]).1));
    assert_eq!(plugin_file_reads::take(), 0);
    Ok(())
}

#[test]
fn a_drop_in_folder_listing_stops_past_its_bound() -> TestResult {
    let fixture = Fixture::new()?;
    let folder = fixture.managed().join("managed-settings.d");
    fs::create_dir_all(&folder)?;
    for index in 0..MAX_DROP_INS {
        fs::write(folder.join(format!("{index:04}.json")), "{}")?;
    }
    assert_eq!(
        drop_in_files(&folder).map(|files| files.len()),
        Ok(MAX_DROP_INS)
    );
    // Entries that are not drop-ins do not count.
    fs::write(folder.join("notes.txt"), "")?;
    assert_eq!(
        drop_in_files(&folder).map(|files| files.len()),
        Ok(MAX_DROP_INS)
    );
    fs::write(folder.join("9999.json"), "{}")?;
    assert_eq!(drop_in_files(&folder), Err(()));
    Ok(())
}

fn linked_source(logical: &Path, real: &Path) -> domain::resource::NativeSourceRef {
    domain::resource::NativeSourceRef {
        id: "codex-linked".into(),
        harness: HarnessId::Codex,
        scope: Scope::User,
        project_id: None,
        logical_path: logical.display().to_string(),
        real_path: real.display().to_string(),
        format: domain::resource::RepresentationFormat::AgentSkill,
        adopted_digest: "digest".into(),
        delivered_bundle_digest: None,
        status: domain::resource::SourceStatus::InSync,
        ownership: domain::resource::SourceOwnership::Uncommitted,
        approved_digest: None,
        observed_digest: None,
    }
}

#[test]
fn a_copy_linked_into_a_plugin_folder_is_that_plugins() -> TestResult {
    let fixture = Fixture::new()?;
    let alias = fixture.home.join(".agents/skills/socratic-reasoning");
    let marketplace = fixture.claude(
        "plugins/marketplaces/agentika/plugins/prompt-engineering/skills/socratic-reasoning",
    );
    assert_eq!(
        linked_plugin(&fixture.environment, &linked_source(&alias, &marketplace)).as_deref(),
        Some("prompt-engineering")
    );
    let cached = fixture.claude("plugins/cache/acme/acme-tools/1.0.0/skills/release-notes");
    assert_eq!(
        linked_plugin(&fixture.environment, &linked_source(&alias, &cached)).as_deref(),
        Some("acme-tools")
    );
    // A link elsewhere (even into a harness's own skills), and a copy that is no link, are no
    // plugin's.
    let own = fixture.claude("skills/socratic-reasoning");
    assert_eq!(
        linked_plugin(&fixture.environment, &linked_source(&alias, &own)),
        None
    );
    assert_eq!(
        linked_plugin(
            &fixture.environment,
            &linked_source(&marketplace, &marketplace)
        ),
        None
    );
    Ok(())
}

#[test]
fn team_plugins_are_the_enabled_ones_from_declared_marketplaces() {
    let settings = br#"{
        "extraKnownMarketplaces": {
            "acme": { "source": { "source": "github", "repo": "acme/agent-plugins" } },
            "local": { "source": { "source": "directory", "path": "/tmp/plugins" } }
        },
        "enabledPlugins": {
            "review-kit@acme": true,
            "old-kit@acme": false,
            "draft@local": true,
            "stray@unknown": true
        }
    }"#;
    assert_eq!(
        super::claude::team_plugins(settings),
        [super::TeamPlugin {
            plugin: "review-kit".to_owned(),
            repository: "github.com/acme/agent-plugins".to_owned(),
        }]
    );
    assert!(super::claude::team_plugins(b"not json").is_empty());
}

#[test]
fn team_plugins_are_read_from_the_committed_settings_only() -> Result<(), Box<dyn std::error::Error>>
{
    let project = tempfile::tempdir()?;
    std::fs::create_dir_all(project.path().join(".claude"))?;
    std::fs::write(
        project.path().join(".claude/settings.local.json"),
        r#"{"extraKnownMarketplaces": {"acme": {"source": {"source": "github", "repo": "acme/tools"}}},
            "enabledPlugins": {"mine@acme": true}}"#,
    )?;
    assert!(super::team_plugins(project.path()).is_empty());
    std::fs::write(
        project.path().join(".claude/settings.json"),
        r#"{"extraKnownMarketplaces": {"acme": {"source": {"source": "github", "repo": "acme/tools"}}},
            "enabledPlugins": {"team@acme": true}}"#,
    )?;
    assert_eq!(super::team_plugins(project.path()).len(), 1);
    Ok(())
}

/// Claude Code's installed copy reads as the plugin's files alone: the markers it keeps at the
/// folder's root (a session's `.in_use/<pid>`, a stale version's `.orphaned_at`) are left out,
/// so a plugin of one root skill holds only its own files.
#[test]
fn an_installed_copy_leaves_out_the_harness_markers() -> TestResult {
    let fixture = Fixture::new()?;
    let folder = fixture.claude("plugins/cache/acme/acme-tools/1.0.0");
    write(&folder.join("SKILL.md"), SKILL)?;
    write(&folder.join(".in_use/4242"), "4242")?;
    write(&folder.join(".orphaned_at"), "1764547200000")?;
    let copy = crate::folder_import::read_installed_plugin(&folder, None)?;
    assert_eq!(
        copy.files
            .iter()
            .map(|file| file.path.as_str())
            .collect::<Vec<_>>(),
        ["SKILL.md"]
    );
    assert_eq!(copy.contents.members, [(None, ResourceKind::Skill)]);
    Ok(())
}

/// A marketplace's catalog is read from the harness's clone of it, and never through a link.
#[test]
fn a_clone_catalog_is_read_locally_and_never_through_a_link() -> TestResult {
    let fixture = Fixture::new()?;
    let clone = fixture.claude("plugins/marketplaces/acme");
    fs::create_dir_all(&clone)?;
    assert_eq!(
        super::read_clone_catalog(&clone, "github.com/acme/tools").err(),
        Some(crate::marketplace::CatalogError::Missing)
    );
    let catalog = r#"{"name": "acme", "plugins": [{"name": "acme-tools", "source": "./tools"}]}"#;
    write(&clone.join(".claude-plugin/marketplace.json"), catalog)?;
    let (read, harness) = super::read_clone_catalog(&clone, "github.com/acme/tools")?;
    assert_eq!(harness, HarnessId::ClaudeCode);
    assert!(
        read.plugin(&domain::upstream::UpstreamName::parse("acme-tools")?)
            .is_some()
    );

    let elsewhere = fixture.home.join("elsewhere");
    write(&elsewhere.join("marketplace.json"), catalog)?;
    fs::remove_dir_all(clone.join(".claude-plugin"))?;
    symlink(&elsewhere, clone.join(".claude-plugin"))?;
    assert!(super::read_clone_catalog(&clone, "github.com/acme/tools").is_err());
    Ok(())
}
