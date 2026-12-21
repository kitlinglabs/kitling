//! Plugin records read from fixture harness homes (never the real `~/.claude` or `~/.codex`).

use super::*;
use crate::test_fixtures::{TestResult, user_target};
use domain::installation::HarnessTarget;
use domain::resource::{ResourceKind, Scope};
use engine::plugin_provision::{PluginInventory, UpstreamPlugin, plugin_targets};
use std::os::unix::fs::symlink;

const SKILL: &str = "---\nname: release-notes\ndescription: Write release notes\n---\n\n# Notes\n";

struct Fixture {
    _dir: tempfile::TempDir,
    home: PathBuf,
    environment: HarnessEnvironment,
}

impl Fixture {
    fn new() -> TestResult<Self> {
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

    fn plugin(&self, skill: &str) -> TestResult<PathBuf> {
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

    fn project(&self, name: &str) -> TestResult<Project> {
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

fn digest_of(text: &str) -> TestResult<BundleDigest> {
    let dir = tempfile::tempdir()?;
    let folder = dir.path().join("release-notes");
    fs::create_dir_all(&folder)?;
    fs::write(folder.join("SKILL.md"), text)?;
    Ok(crate::folder_import::read_folder(&folder)?.digest)
}

fn target(harness: HarnessId, project: Option<&Project>) -> HarnessTarget {
    let user = user_target(harness, "/nowhere");
    match project {
        None => user,
        Some(project) => HarnessTarget {
            id: crate::test_id(format!("{}-{}", harness.wire_value(), project.id)),
            scope: Scope::Project,
            project_id: Some(project.id.clone()),
            ..user
        },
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
    let elsewhere = fixture.home.join("elsewhere.json");
    enable(&elsewhere, true)?;
    symlink(
        &elsewhere,
        Path::new(&project.path).join(".claude/settings.local.json"),
    )?;
    assert!(
        is_empty(&fixture.observe(std::slice::from_ref(&project)).1),
        "a linked local file may say false; Kitling cannot read it, so it decides nothing"
    );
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
    fixture.plugin(SKILL)?;
    fixture.records("{\"version\": 2, \"plugins\": {}}")?;
    let project = fixture.project("clone")?;
    enable(
        &Path::new(&project.path).join(".claude/settings.json"),
        true,
    )?;
    let (_, inventory) = fixture.observe(std::slice::from_ref(&project));
    assert!(
        is_empty(&inventory),
        "the clone enables it, but the user's own records install nothing: {inventory:?}"
    );

    fs::remove_file(fixture.claude("plugins/installed_plugins.json"))?;
    assert!(
        is_empty(&fixture.observe(std::slice::from_ref(&project)).1),
        "with no records file at all, nothing either"
    );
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
    let users_edited_copy = digest_of("# Edited\n")?;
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
            &users_edited_copy,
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
        assert!(
            provided(
                &inventory,
                &users_edited_copy,
                Some(&upstream),
                &targets,
                projects
            )
            .is_empty()
        );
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

    let elsewhere = fixture.home.join("records.json");
    write(
        &elsewhere,
        &format!("{{\"version\": 2, \"plugins\": {{{record}}}}}"),
    )?;
    fs::remove_file(fixture.claude("plugins/installed_plugins.json"))?;
    symlink(&elsewhere, fixture.claude("plugins/installed_plugins.json"))?;
    assert!(
        is_empty(&fixture.observe(&[]).1),
        "a records file that is a symlink is not followed"
    );
    Ok(())
}

#[test]
fn a_record_path_outside_the_cache_or_through_a_symlink_is_ignored() -> TestResult {
    let fixture = Fixture::new()?;
    enable(&fixture.claude("settings.json"), true)?;

    let outside = fixture.home.join("outside/acme-tools");
    write(&outside.join("skills/release-notes/SKILL.md"), SKILL)?;
    fixture.install(&outside, "user", None)?;
    assert!(is_empty(&fixture.observe(&[]).1), "outside the cache");

    let escaping = fixture.claude("plugins/cache/acme/../../../outside/acme-tools");
    fixture.install(&escaping, "user", None)?;
    assert!(is_empty(&fixture.observe(&[]).1), "escapes with ..");

    let linked = fixture.claude("plugins/cache/acme/acme-tools");
    fs::create_dir_all(linked.parent().ok_or("no parent")?)?;
    symlink(&outside, &linked)?;
    fixture.install(&linked, "user", None)?;
    assert!(
        is_empty(&fixture.observe(&[]).1),
        "through a symlinked folder"
    );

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

fn codex_plugin(fixture: &Fixture, version: &str) -> TestResult<PathBuf> {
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

#[test]
fn codex_marks_bundled_local_marketplaces_only() -> TestResult {
    let fixture = Fixture::new()?;
    let write_skill = |marketplace: &str, plugin: &str| -> TestResult {
        let folder = fixture
            .home
            .join(".codex/plugins/cache")
            .join(marketplace)
            .join(plugin)
            .join("1.0.0");
        write(&folder.join("skills/release-notes/SKILL.md"), SKILL)
    };
    write_skill("openai-bundled", "visualize")?;
    write_skill("openai-primary-runtime", "documents")?;
    write_skill("openai-future", "helper")?;
    write_skill("my-tools", "scratchpad")?;
    let bundled_source = fixture
        .home
        .join(".codex/.tmp/bundled-marketplaces/openai-future");
    let user_source = fixture.home.join("my-tools");
    write(
        &fixture.home.join(".codex/config.toml"),
        &format!(
            "[marketplaces.openai-bundled]\n\
             source_type = \"local\"\n\
             source = \"{bundled}\"\n\n\
             [marketplaces.openai-primary-runtime]\n\
             source_type = \"local\"\n\
             source = \"/tmp/codex-primary-runtime/plugins/openai-primary-runtime\"\n\n\
             [marketplaces.openai-future]\n\
             source_type = \"local\"\n\
             source = \"{future}\"\n\n\
             [marketplaces.my-tools]\n\
             source_type = \"local\"\n\
             source = \"{user}\"\n\n\
             [plugins.\"visualize@openai-bundled\"]\nenabled = true\n\
             [plugins.\"documents@openai-primary-runtime\"]\nenabled = true\n\
             [plugins.\"helper@openai-future\"]\nenabled = true\n\
             [plugins.\"scratchpad@my-tools\"]\nenabled = true\n",
            bundled = fixture
                .home
                .join(".codex/.tmp/bundled-marketplaces/openai-bundled")
                .display(),
            future = bundled_source.display(),
            user = user_source.display(),
        ),
    )?;
    let (_, inventory) = fixture.observe(&[]);
    let bundled_of = |plugin: &str| {
        inventory
            .members()
            .iter()
            .find(|member| member.plugin == plugin)
            .map(|member| member.bundled)
    };
    assert_eq!(bundled_of("visualize"), Some(true));
    assert_eq!(bundled_of("documents"), Some(true));
    assert_eq!(bundled_of("helper"), Some(true));
    assert_eq!(bundled_of("scratchpad"), Some(false));
    assert_eq!(
        engine::plugin_provision::user_plugins(&inventory)
            .into_iter()
            .map(|plugin| plugin.plugin)
            .collect::<Vec<_>>(),
        ["scratchpad"]
    );
    Ok(())
}

#[test]
fn codex_never_marks_a_marketplace_escaping_the_bundled_folder_as_bundled() -> TestResult {
    let fixture = Fixture::new()?;
    for (marketplace, plugin) in [("escaped", "scratchpad"), ("escaped-missing", "notes")] {
        write(
            &fixture
                .home
                .join(".codex/plugins/cache")
                .join(marketplace)
                .join(plugin)
                .join("1.0.0/skills/release-notes/SKILL.md"),
            SKILL,
        )?;
    }
    fs::create_dir_all(fixture.home.join(".codex/.tmp/bundled-marketplaces"))?;
    fs::create_dir_all(fixture.home.join("escaped"))?;
    let escaping = |name: &str| {
        fixture
            .home
            .join(".codex/.tmp/bundled-marketplaces/../../..")
            .join(name)
    };
    write(
        &fixture.home.join(".codex/config.toml"),
        &format!(
            "[marketplaces.escaped]\n\
             source_type = \"local\"\n\
             source = \"{existing}\"\n\n\
             [marketplaces.escaped-missing]\n\
             source_type = \"local\"\n\
             source = \"{missing}\"\n\n\
             [plugins.\"scratchpad@escaped\"]\nenabled = true\n\
             [plugins.\"notes@escaped-missing\"]\nenabled = true\n",
            existing = escaping("escaped").display(),
            missing = escaping("escaped-missing").display(),
        ),
    )?;
    let (_, inventory) = fixture.observe(&[]);
    let bundled_of = |plugin: &str| {
        inventory
            .members()
            .iter()
            .find(|member| member.plugin == plugin)
            .map(|member| member.bundled)
    };
    assert_eq!(bundled_of("scratchpad"), Some(false));
    assert_eq!(bundled_of("notes"), Some(false));
    Ok(())
}

fn enabled_user_plugin(fixture: &Fixture) -> TestResult<PathBuf> {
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
fn a_trusted_projects_false_or_unreadable_settings_leave_the_user_target_provided() -> TestResult {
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

    enable(
        &Path::new(&project.path).join(".claude/settings.local.json"),
        false,
    )?;
    assert_eq!(
        provided(&fixture.observe(projects).1, &digest, None, &user, projects),
        ["claude-code-user"],
        "a user copy would load in every other repo too, so one Project turning it off adds none"
    );

    write(
        &Path::new(&project.path).join(".claude/settings.local.json"),
        "not json",
    )?;
    assert_eq!(
        provided(&fixture.observe(projects).1, &digest, None, &user, projects),
        ["claude-code-user"],
        "settings Kitling cannot read decide nothing about the user Target"
    );

    assert_eq!(
        provided(&fixture.observe(&[]).1, &digest, None, &user, &[]),
        ["claude-code-user"],
        "a Project the caller does not pass (not trusted) decides nothing"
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

    let elsewhere = fixture.home.join("elsewhere/.claude");
    enable(&elsewhere.join("settings.json"), true)?;
    symlink(&elsewhere, Path::new(&project.path).join(".claude"))?;
    let targets = [
        target(HarnessId::ClaudeCode, None),
        target(HarnessId::ClaudeCode, Some(&project)),
    ];
    assert_eq!(
        provided(
            &fixture.observe(projects).1,
            &digest,
            None,
            &targets,
            projects
        ),
        ["claude-code-user"],
        "a Project `.claude` linked elsewhere is never read through, so only the user Target counts"
    );

    let cache = fixture.claude("plugins/cache");
    let moved = fixture.home.join("moved-cache");
    fs::rename(&cache, &moved)?;
    symlink(&moved, &cache)?;
    fixture.install(&folder, "user", None)?;
    assert!(
        is_empty(&fixture.observe(&[]).1),
        "a plugin cache that is a link is never read through"
    );
    Ok(())
}

#[test]
fn a_manifest_declared_skills_folder_is_read() -> TestResult {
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
    Ok(())
}

#[test]
fn a_root_skill_plugins_manifest_is_not_part_of_the_skill() -> TestResult {
    let fixture = Fixture::new()?;
    enable(&fixture.claude("settings.json"), true)?;
    let folder = fixture.claude("plugins/cache/acme/acme-tools/1.0.0");
    write(&folder.join("SKILL.md"), SKILL)?;
    write(
        &folder.join(".claude-plugin/plugin.json"),
        "{\"name\":\"acme-tools\"}",
    )?;
    fixture.install(&folder, "user", None)?;
    let user = [target(HarnessId::ClaudeCode, None)];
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

fn installed_digest(folder: &Path, path: &str, kind: ResourceKind) -> TestResult<BundleDigest> {
    let (files, _) = crate::folder_import::read_plugin_folder(folder)?;
    let snapshot =
        domain::upstream::UpstreamSnapshot::new(CommitId::parse(&"a".repeat(40))?, files)?;
    let path = UpstreamPath::parse(path)?;
    let files = crate::marketplace::plugin::member_files(&snapshot, Some(&path));
    let name = path.as_str().rsplit('/').next().ok_or("no name")?;
    Ok(crate::folder_import::read_upstream(kind, name, &files)?.digest)
}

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

/// Cursor reads Claude Code's plugin folders for skills only; reusing that read on a later
/// observation must not take Claude Code's own agents and commands away.
#[test]
fn a_reused_plugin_folder_keeps_each_harnesss_own_member_kinds() -> TestResult {
    let fixture = Fixture::new()?;
    let folder = enabled_user_plugin(&fixture)?;
    write(
        &folder.join("agents/reviewer.md"),
        "---\nname: reviewer\ndescription: Reviews code\n---\n\nReview it.\n",
    )?;
    write(
        &folder.join("commands/ship.md"),
        "---\ndescription: Ship it\n---\n\nShip the release.\n",
    )?;
    let active = [HarnessId::ClaudeCode, HarnessId::Cursor];
    let members = |read: &PluginRead| {
        let mut members = read
            .plugins
            .members
            .iter()
            .map(|member| {
                (
                    member.harness,
                    format!("{:?}", member.kind),
                    member.path.clone(),
                )
            })
            .collect::<Vec<_>>();
        members.sort();
        members
    };
    let member = |harness, kind: ResourceKind, path: &str| {
        (harness, format!("{kind:?}"), Some(path.to_owned()))
    };
    let mut expected = vec![
        member(
            HarnessId::ClaudeCode,
            ResourceKind::Skill,
            "skills/release-notes",
        ),
        member(
            HarnessId::ClaudeCode,
            ResourceKind::Agent,
            "agents/reviewer.md",
        ),
        member(
            HarnessId::ClaudeCode,
            ResourceKind::Command,
            "commands/ship.md",
        ),
        member(
            HarnessId::Cursor,
            ResourceKind::Skill,
            "skills/release-notes",
        ),
    ];
    expected.sort();

    plugin_file_reads::reset();
    let first = read_plugins(&fixture.environment, &active, &[], None)
        .ok_or("a first observation always reads")?;
    let first_reads = plugin_file_reads::take();
    assert_eq!(members(&first), expected);

    // A record change that leaves the plugin folder's entries untouched.
    write(
        &fixture.claude("settings.json"),
        "{\"enabledPlugins\": {\"acme-tools@acme\": true}, \"theme\": \"dark\"}",
    )?;
    let second = read_plugins(&fixture.environment, &active, &[], Some(&first.state))
        .ok_or("a changed record is read")?;
    assert_eq!(members(&second), expected);
    assert_eq!(
        first_reads, 4,
        "both harnesses share one read: the manifest, SKILL.md, the agent, and the command"
    );
    Ok(())
}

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
        [HarnessId::ClaudeCode, HarnessId::Antigravity]
    );
    assert_eq!(
        plugin_harnesses_loading(ResourceKind::Skill),
        [
            HarnessId::ClaudeCode,
            HarnessId::Codex,
            HarnessId::Antigravity,
            HarnessId::Gemini,
            HarnessId::Copilot
        ],
        "Cursor loads Claude Code's plugins but never waits for them"
    );
    assert!(plugin_harnesses_loading(ResourceKind::Instruction).is_empty());
    Ok(())
}

/// Codex turns one skill of a plugin off with `[[skills.config]]`, by the name it gives the
/// skill (`<manifest name>:<skill>`) or by its `SKILL.md` path, the last matching entry winning.
/// Claude Code has no such switch.
#[test]
fn codex_reads_which_plugin_skills_its_settings_turn_off() -> TestResult {
    let fixture = Fixture::new()?;
    let folder = codex_plugin(&fixture, "1.0.0")?;
    write(
        &folder.join("skills/changelog/SKILL.md"),
        &SKILL.replace("name: release-notes", "name: changelog"),
    )?;
    write(
        &folder.join(".codex-plugin/plugin.json"),
        r#"{"name": "tools"}"#,
    )?;
    enabled_user_plugin(&fixture)?;
    let config = fixture.home.join(".codex/config.toml");
    let enabled = "[plugins.\"acme-tools@acme\"]\nenabled = true\n";
    let switches = || {
        let (_, inventory) = fixture.observe(&[]);
        let mut switches = inventory
            .members()
            .iter()
            .map(|member| {
                (
                    member.harness,
                    member
                        .switch
                        .as_ref()
                        .map(|switch| (switch.name.clone(), switch.off)),
                )
            })
            .collect::<Vec<_>>();
        switches.sort();
        switches
    };
    let on = |name: &str, off: bool| (HarnessId::Codex, Some((name.to_owned(), off)));

    write(&config, enabled)?;
    assert_eq!(
        switches(),
        [
            (HarnessId::ClaudeCode, None),
            on("tools:changelog", false),
            on("tools:release-notes", false),
        ],
        "named by the manifest; Claude Code has no switch"
    );

    let off_by_name =
        format!("{enabled}[[skills.config]]\nname = \"tools:release-notes\"\nenabled = false\n");
    write(&config, &off_by_name)?;
    assert_eq!(
        switches(),
        [
            (HarnessId::ClaudeCode, None),
            on("tools:changelog", false),
            on("tools:release-notes", true),
        ],
        "only the one skill is off"
    );

    let entrypoint = folder.join("skills/release-notes/SKILL.md");
    write(
        &config,
        &format!(
            "{off_by_name}[[skills.config]]\npath = \"{}\"\nenabled = true\n",
            entrypoint.display()
        ),
    )?;
    assert_eq!(
        switches()[2],
        on("tools:release-notes", false),
        "a later entry for its path turns it on again"
    );

    write(
        &config,
        &format!(
            "{enabled}[[skills.config]]\nname = \"tools:release-notes\"\npath = \"{}\"\nenabled = false\n",
            entrypoint.display()
        ),
    )?;
    assert_eq!(
        switches()[2],
        on("tools:release-notes", false),
        "an entry with two selectors is not a rule"
    );
    Ok(())
}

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

    fs::remove_dir_all(&folder)?;
    write(&folder.join("SKILL.md"), SKILL)?;
    write(&folder.join(".orphaned_at"), "1795210251199")?;
    fs::create_dir_all(folder.join(".in_use"))?;
    symlink(fixture.home.join("elsewhere"), folder.join(".in_use/4242"))?;
    let (_, inventory) = fixture.observe(&[]);
    let [skill] = inventory.members() else {
        return Err(
            format!("a marker that is a link does not void a root skill: {inventory:?}").into(),
        );
    };
    assert_eq!(skill.path, None);
    assert_eq!(
        skill.digest,
        digest_of(SKILL)?,
        "a root skill never takes the markers into the skill"
    );
    Ok(())
}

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

    let outside = fixture.home.join("elsewhere/acme");
    fs::create_dir_all(&outside)?;
    known(&outside)?;
    assert_eq!(
        fixture.observe(&[]).1.members()[0].marketplace_clone,
        None,
        "a clone outside the marketplaces folder"
    );
    let linked = fixture.claude("plugins/marketplaces/linked");
    symlink(&outside, &linked)?;
    known(&linked)?;
    assert_eq!(
        fixture.observe(&[]).1.members()[0].marketplace_clone,
        None,
        "a clone reached through a link"
    );
    known(&fixture.claude("plugins/marketplaces/../cache"))?;
    assert_eq!(
        fixture.observe(&[]).1.members()[0].marketplace_clone,
        None,
        "a clone path leaving the marketplaces folder"
    );
    Ok(())
}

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

    fixture.records("{\"version\": 2, \"plugins\": {}}")?;
    let (_, inventory) = fixture.observe(&[]);
    assert!(is_empty(&inventory));
    assert!(
        disabled(&inventory).is_empty(),
        "uninstalled: no record names it, so it is neither provided nor disabled"
    );

    codex_plugin(&fixture, "1.0.0")?;
    assert_eq!(
        disabled(&fixture.observe(&[]).1),
        [(HarnessId::Codex, "acme-tools".to_owned())],
        "Codex: a cached plugin no config enables"
    );
    Ok(())
}

#[test]
fn a_plugin_over_the_bundle_limits_is_skipped_before_any_file_is_read() -> TestResult {
    let fixture = Fixture::new()?;
    let folder = enabled_user_plugin(&fixture)?;
    fs::create_dir_all(folder.join("assets"))?;
    let sparse_so_nothing_is_written_to_disk = fs::File::create(folder.join("assets/model.bin"))?;
    sparse_so_nothing_is_written_to_disk
        .set_len(crate::bundle_entries::MAX_BUNDLE_FILE_BYTES + 1)?;
    plugin_file_reads::reset();
    let (_, inventory) = fixture.observe(&[]);
    assert!(is_empty(&inventory));
    assert_eq!(plugin_file_reads::take(), 0, "no plugin file was read");

    fs::remove_dir_all(folder.join("assets"))?;
    symlink(fixture.home.join("elsewhere"), folder.join("link"))?;
    plugin_file_reads::reset();
    assert!(
        is_empty(&fixture.observe(&[]).1),
        "a symlink anywhere in the plugin voids it the same way"
    );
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
    fs::write(folder.join("notes.txt"), "")?;
    assert_eq!(
        drop_in_files(&folder).map(|files| files.len()),
        Ok(MAX_DROP_INS),
        "entries that are not drop-ins do not count"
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
    let own = fixture.claude("skills/socratic-reasoning");
    assert_eq!(
        linked_plugin(&fixture.environment, &linked_source(&alias, &own)),
        None,
        "a link into a harness's own skills is no plugin's"
    );
    assert_eq!(
        linked_plugin(
            &fixture.environment,
            &linked_source(&marketplace, &marketplace)
        ),
        None,
        "a copy that is no link is no plugin's"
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
            harness: HarnessId::ClaudeCode,
            plugin: "review-kit".to_owned(),
            repository: "github.com/acme/agent-plugins".to_owned(),
        }]
    );
    assert!(super::claude::team_plugins(b"not json").is_empty());
}

#[test]
fn team_plugins_are_read_from_the_committed_settings_only() -> TestResult {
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

#[test]
fn codex_team_plugins_are_read_from_committed_config() -> TestResult {
    let project = tempfile::tempdir()?;
    std::fs::create_dir_all(project.path().join(".claude"))?;
    std::fs::create_dir_all(project.path().join(".codex"))?;
    std::fs::write(
        project.path().join(".claude/settings.json"),
        r#"{"extraKnownMarketplaces": {"acme": {"source": {"source": "github", "repo": "acme/tools"}}},
            "enabledPlugins": {"claude-only@acme": true}}"#,
    )?;
    std::fs::write(
        project.path().join(".codex/config.toml"),
        r#"
[marketplaces.acme]
source_type = "git"
source = "https://github.com/acme/tools"

[marketplaces.local]
source_type = "local"
source = "/tmp/local"

[plugins."codex-only@acme"]
enabled = true

[plugins."off@acme"]
enabled = false

[plugins."local-plug@local"]
enabled = true
"#,
    )?;
    assert_eq!(
        super::team_plugins(project.path()),
        [
            super::TeamPlugin {
                harness: HarnessId::ClaudeCode,
                plugin: "claude-only".to_owned(),
                repository: "github.com/acme/tools".to_owned(),
            },
            super::TeamPlugin {
                harness: HarnessId::Codex,
                plugin: "codex-only".to_owned(),
                repository: "github.com/acme/tools".to_owned(),
            },
        ]
    );
    Ok(())
}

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
    let read = super::read_clone_catalog(&clone, "github.com/acme/tools");
    assert!(
        matches!(&read, Err(crate::marketplace::CatalogError::Invalid(reason)) if reason == "its folder is a link"),
        "{read:?}"
    );
    Ok(())
}

/// Gemini CLI loads an extension's skills unless `extension-enablement.json` turns the
/// extension off where it runs; `skills.disabled` in its settings turns one skill off by its
/// bare name, in any case. A linked extension and an install in progress provide nothing.
#[test]
fn gemini_extensions_provide_their_skills_and_settings_turn_one_off() -> TestResult {
    let fixture = Fixture::new()?;
    let extensions = fixture.home.join(".gemini/extensions");
    let extension = extensions.join("acme");
    write(
        &extension.join("gemini-extension.json"),
        r#"{"name": "acme", "version": "1.0.0"}"#,
    )?;
    write(&extension.join("skills/release-notes/SKILL.md"), SKILL)?;
    write(
        &extensions.join("linked/gemini-extension.json"),
        r#"{"name": "linked", "version": "1.0.0"}"#,
    )?;
    write(&extensions.join("linked/skills/notes/SKILL.md"), SKILL)?;
    write(
        &extensions.join("linked/.gemini-extension-install.json"),
        r#"{"type": "link", "source": "/elsewhere"}"#,
    )?;
    write(&extensions.join("half.lock/skills/notes/SKILL.md"), SKILL)?;
    let observe = || {
        let read = read_plugins(&fixture.environment, &[HarnessId::Gemini], &[], None)
            .unwrap_or_else(|| panic!("a first observation always reads"));
        read.plugins
            .members
            .iter()
            .map(|member| {
                (
                    member.plugin.clone(),
                    member.user,
                    member
                        .switch
                        .as_ref()
                        .map(|switch| (switch.name.clone(), switch.off)),
                )
            })
            .collect::<Vec<_>>()
    };
    let loaded = |off| {
        (
            "acme".to_owned(),
            true,
            Some(("release-notes".to_owned(), off)),
        )
    };

    assert_eq!(
        observe(),
        [loaded(false)],
        "only the installed extension, on by default"
    );

    let settings = fixture.home.join(".gemini/settings.json");
    write(&settings, r#"{"skills": {"disabled": ["Release-Notes"]}}"#)?;
    assert_eq!(observe(), [loaded(true)], "turned off by name, in any case");

    write(&settings, "{}")?;
    write(
        &extensions.join("extension-enablement.json"),
        &format!(
            r#"{{"acme": {{"overrides": ["!{}/*"]}}}}"#,
            fixture.home.display()
        ),
    )?;
    assert!(
        observe().is_empty(),
        "an extension turned off in the home folder loads nothing there"
    );
    Ok(())
}

/// Copilot CLI lists its plugins in `config.json` (with `//` comment lines); `enabledPlugins` in
/// `settings.json` decides over a plugin's `enabled`, and `disabledSkills` turns one skill off by
/// its bare name, in any case. Shapes as Copilot CLI 1.0.122 writes them.
#[test]
fn copilot_plugins_provide_their_skills_and_settings_turn_one_off() -> TestResult {
    let fixture = Fixture::new()?;
    let copilot = fixture.home.join(".copilot");
    let installed = copilot.join("installed-plugins/awesome-copilot/aks-skills");
    write(&installed.join("skills/release-notes/SKILL.md"), SKILL)?;
    let direct = copilot.join("installed-plugins/_direct/acme-tools-323964e6");
    write(
        &direct.join("skills/changelog/SKILL.md"),
        &SKILL.replace("release-notes", "changelog"),
    )?;
    write(
        &copilot.join("config.json"),
        &format!(
            "// User settings belong in settings.json.\n// This file is managed automatically.\n\
             {{\"installedPlugins\": [\
             {{\"name\": \"acme-tools\", \"marketplace\": \"\", \"enabled\": false, \"cache_path\": {:?}}},\
             {{\"name\": \"aks-skills\", \"marketplace\": \"awesome-copilot\", \"version\": \"1.0.20\", \
             \"cache_path\": {:?}, \"enabled\": true}}]}}",
            direct.display().to_string(),
            installed.display().to_string()
        ),
    )?;
    let settings = copilot.join("settings.json");
    let observe = || {
        let read = read_plugins(&fixture.environment, &[HarnessId::Copilot], &[], None)
            .unwrap_or_else(|| panic!("a first observation always reads"));
        let mut members = read
            .plugins
            .members
            .iter()
            .map(|member| {
                (
                    member.plugin.clone(),
                    member
                        .switch
                        .as_ref()
                        .map(|switch| (switch.name.clone(), switch.off)),
                )
            })
            .collect::<Vec<_>>();
        members.sort();
        members
    };
    let loaded =
        |plugin: &str, skill: &str, off| (plugin.to_owned(), Some((skill.to_owned(), off)));

    write(&settings, "{\"enabledPlugins\": {}}")?;
    assert_eq!(
        observe(),
        [loaded("aks-skills", "release-notes", false)],
        "the direct install is off in config.json"
    );

    write(
        &settings,
        "{\"enabledPlugins\": {\"aks-skills@awesome-copilot\": false, \"acme-tools\": true}, \
         \"disabledSkills\": [\"Changelog\"]}",
    )?;
    assert_eq!(
        observe(),
        [loaded("acme-tools", "changelog", true)],
        "settings.json decides over config.json, and turns a skill off in any case"
    );
    Ok(())
}

/// Cursor loads the user-scope plugins Claude Code has on, as Claude Code's, but not when its
/// own third-party setting is off; Claude Code's managed settings do not reach it.
#[test]
fn cursor_loads_claude_codes_plugins_unless_its_third_party_setting_is_off() -> TestResult {
    let fixture = Fixture::new()?;
    enabled_user_plugin(&fixture)?;
    let observe = || {
        let read = read_plugins(
            &fixture.environment,
            &[HarnessId::ClaudeCode, HarnessId::Cursor],
            &[],
            None,
        )
        .unwrap_or_else(|| panic!("a first observation always reads"));
        let mut members = read
            .plugins
            .members
            .iter()
            .map(|member| (member.harness, member.from, member.user))
            .collect::<Vec<_>>();
        members.sort();
        members
    };
    assert_eq!(
        observe(),
        [
            (HarnessId::ClaudeCode, None, true),
            (HarnessId::Cursor, Some(HarnessId::ClaudeCode), true)
        ]
    );

    enable(&fixture.managed().join("managed-settings.json"), false)?;
    assert_eq!(
        observe(),
        [(HarnessId::Cursor, Some(HarnessId::ClaudeCode), true)],
        "Cursor reads no managed settings"
    );

    enable(&fixture.claude("settings.json"), false)?;
    assert!(observe().is_empty(), "off in Claude Code, off in Cursor");

    enable(&fixture.claude("settings.json"), true)?;
    let storage = fixture.home.join(if cfg!(target_os = "macos") {
        "Library/Application Support/Cursor/User/globalStorage/state.vscdb"
    } else {
        ".config/Cursor/User/globalStorage/state.vscdb"
    });
    fs::create_dir_all(storage.parent().ok_or("no parent")?)?;
    let connection = rusqlite::Connection::open(&storage)?;
    connection.execute_batch("CREATE TABLE ItemTable (key TEXT UNIQUE, value BLOB)")?;
    connection.execute(
        "INSERT INTO ItemTable (key, value) VALUES (?1, ?2)",
        [
            "src.vs.platform.reactivestorage.browser.reactiveStorageServiceImpl.persistentStorage.applicationUser",
            r#"{"thirdPartyExtensibilityEnabled": false}"#,
        ],
    )?;
    drop(connection);
    assert!(
        observe().is_empty(),
        "Cursor's third-party setting off, and Claude Code's managed false still holds"
    );
    Ok(())
}

#[test]
fn amp_loads_every_cached_version_of_claude_codes_plugins_unless_a_placeholder_hides_it()
-> TestResult {
    let fixture = Fixture::new()?;
    let current = fixture.plugin(SKILL)?;
    fixture.install(&current, "user", None)?;
    let turned_off_in_claude_code = false;
    enable(&fixture.claude("settings.json"), turned_off_in_claude_code)?;
    let older_version_claude_code_left_behind =
        fixture.claude("plugins/cache/acme/acme-tools/0.9.0");
    write(
        &older_version_claude_code_left_behind.join("skills/release-notes/SKILL.md"),
        SKILL,
    )?;
    write(
        &older_version_claude_code_left_behind.join(".orphaned_at"),
        "1796630430763",
    )?;
    let observe = || {
        let read = read_plugins(&fixture.environment, &[HarnessId::Amp], &[], None)
            .unwrap_or_else(|| panic!("a first observation always reads"));
        let mut members = read
            .plugins
            .members
            .iter()
            .map(|member| {
                (
                    member.version.clone(),
                    member.from,
                    member.user,
                    member.switch.clone(),
                )
            })
            .collect::<Vec<_>>();
        members.sort_by(|left, right| left.0.cmp(&right.0));
        members
    };
    let switch = |off| {
        Some(engine::read_models::SkillSwitch {
            name: "release-notes".into(),
            off,
        })
    };
    assert_eq!(
        observe(),
        [
            (
                Some("0.9.0".into()),
                Some(HarnessId::ClaudeCode),
                true,
                switch(false)
            ),
            (
                Some("1.0.0".into()),
                Some(HarnessId::ClaudeCode),
                true,
                switch(false)
            ),
        ],
        "Claude Code's settings and records are not read"
    );

    crate::skill_placeholders::write(&fixture.environment, HarnessId::Amp, "release-notes")?;
    assert!(
        observe()
            .iter()
            .all(|(_, _, _, switch)| switch.as_ref().is_some_and(|switch| switch.off)),
        "the placeholder turns it off in every version"
    );
    let first =
        read_plugins(&fixture.environment, &[HarnessId::Amp], &[], None).ok_or("first read")?;
    crate::skill_placeholders::remove(&fixture.environment, HarnessId::Amp, "release-notes")?;
    assert!(
        read_plugins(
            &fixture.environment,
            &[HarnessId::Amp],
            &[],
            Some(&first.state)
        )
        .is_some(),
        "removing a placeholder is a change"
    );
    Ok(())
}

#[test]
fn cursors_own_marketplace_plugins_are_only_cached_never_provided() -> TestResult {
    let fixture = Fixture::new()?;
    let version = fixture
        .home
        .join(".cursor/plugins/cache/cursor-public/pstack/397c8660");
    write(&version.join("skills/release-notes/SKILL.md"), SKILL)?;
    write(
        &version.join(".cursor-plugin/plugin.json"),
        "{\"name\":\"pstack\"}",
    )?;
    write(&version.join(cursor::CACHE_COMPLETE), "")?;
    let downloading = fixture
        .home
        .join(".cursor/plugins/cache/cursor-public/thermos/e46364b8");
    write(&downloading.join("skills/thermos/SKILL.md"), SKILL)?;
    let observe = |previous: Option<&PluginReadState>| {
        read_plugins(&fixture.environment, &[HarnessId::Cursor], &[], previous)
    };

    let first = observe(None).ok_or("first read")?;
    assert!(
        first.plugins.members.is_empty(),
        "nothing on disk says it is on"
    );
    assert_eq!(
        first
            .plugins
            .cached
            .iter()
            .map(|member| (member.plugin.as_str(), member.path.as_deref(), member.from))
            .collect::<Vec<_>>(),
        [("pstack", Some("skills/release-notes"), None)],
        "a version Cursor has not finished downloading is left out"
    );
    assert!(observe(Some(&first.state)).is_none());

    write(&downloading.join(cursor::CACHE_COMPLETE), "")?;
    let finished = observe(Some(&first.state)).ok_or("the finished download is a change")?;
    assert_eq!(finished.plugins.cached.len(), 2);
    Ok(())
}

#[test]
fn pi_kiro_and_cline_plugins_are_counted_and_a_new_one_is_a_change() -> TestResult {
    let fixture = Fixture::new()?;
    let active = [HarnessId::Pi, HarnessId::Kiro, HarnessId::Cline];
    write(
        &fixture.home.join(".pi/agent/settings.json"),
        r#"{"packages": ["git:github.com/acme/pi-skills", "npm:@acme/tools"]}"#,
    )?;
    fs::create_dir_all(fixture.home.join(".kiro/powers/installed/stripe"))?;
    fs::create_dir_all(
        fixture
            .home
            .join(".cline/plugins/_installed/github/notes-1a2b"),
    )?;
    let first = read_plugins(&fixture.environment, &active, &[], None).ok_or("first read")?;
    assert_eq!(
        first.plugins.unread,
        [
            (HarnessId::Pi, 2),
            (HarnessId::Kiro, 1),
            (HarnessId::Cline, 1)
        ]
    );
    assert!(first.plugins.members.is_empty());
    assert!(read_plugins(&fixture.environment, &active, &[], Some(&first.state)).is_none());

    fs::create_dir_all(
        fixture
            .home
            .join(".cline/plugins/_installed/github/lint-3c4d"),
    )?;
    let changed = read_plugins(&fixture.environment, &active, &[], Some(&first.state))
        .ok_or("a new Cline plugin is a change")?;
    assert_eq!(changed.plugins.unread[2], (HarnessId::Cline, 2));
    Ok(())
}

#[test]
fn antigravity_plugins_respect_config_json_enablement_and_fail_closed() -> TestResult {
    let fixture = Fixture::new()?;
    let active = [HarnessId::Antigravity];
    let enabled_plugin = fixture.home.join(".gemini/config/plugins/firebase");
    write(
        &enabled_plugin.join(".antigravity-plugin/plugin.json"),
        r#"{"name": "firebase", "version": "1.0.3"}"#,
    )?;
    write(&enabled_plugin.join("skills/release-notes/SKILL.md"), SKILL)?;
    write(
        &enabled_plugin.join("agents/auditor.md"),
        "---\nname: auditor\ndescription: Audits code\n---\n\nAudit everything.\n",
    )?;
    // Antigravity knows a plugin by its folder's name, whatever its manifest calls it.
    let disabled_plugin = fixture.home.join(".gemini/config/plugins/off-pack");
    write(
        &disabled_plugin.join("plugin.json"),
        r#"{"name": "Off Pack", "version": "0.1.0"}"#,
    )?;
    write(&disabled_plugin.join("skills/hidden-skill/SKILL.md"), SKILL)?;
    write(
        &fixture.home.join(".gemini/config/config.json"),
        r#"{"plugins": {"firebase": {"enabled": true}, "off-pack": {"enabled": false}}}"#,
    )?;

    let first = read_plugins(&fixture.environment, &active, &[], None).ok_or("first read")?;
    let mut members: Vec<_> = first
        .plugins
        .members
        .iter()
        .map(|member| {
            (
                member.kind,
                member.path.as_deref(),
                member.plugin.as_str(),
                member.version.as_deref(),
            )
        })
        .collect();
    members.sort_by_key(|member| member.1);
    assert_eq!(
        members,
        [
            (
                ResourceKind::Agent,
                Some("agents/auditor.md"),
                "firebase",
                Some("1.0.3")
            ),
            (
                ResourceKind::Skill,
                Some("skills/release-notes"),
                "firebase",
                Some("1.0.3")
            ),
        ]
    );
    assert_eq!(first.plugins.disabled.len(), 1);
    assert_eq!(first.plugins.disabled[0].plugin, "off-pack");
    assert!(read_plugins(&fixture.environment, &active, &[], Some(&first.state)).is_none());

    write(&fixture.home.join(".gemini/config/config.json"), "{broken")?;
    let broken = read_plugins(&fixture.environment, &active, &[], Some(&first.state))
        .ok_or("broken config is a change")?;
    assert!(
        broken.plugins.members.is_empty(),
        "a malformed config.json fails closed"
    );
    Ok(())
}
