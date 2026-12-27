use super::*;
use crate::test_fixtures::TestResult;
use std::collections::BTreeMap;
use std::fs;

fn skill_file(path: &str, content: &str) -> SkillFile {
    SkillFile {
        relative_path: path.to_owned(),
        content: content.as_bytes().to_vec(),
        executable: false,
    }
}

fn skill(name: &str) -> Vec<SkillFile> {
    vec![skill_file(
        "SKILL.md",
        &format!("---\nname: {name}\ndescription: Review a diff\n---\n\n# Review\n"),
    )]
}

fn json_at(path: &Path) -> TestResult<Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn write(path: &Path, content: &str) -> TestResult {
    fs::create_dir_all(path.parent().ok_or("no parent")?)?;
    fs::write(path, content)?;
    Ok(())
}

fn tree(root: &Path) -> TestResult<BTreeMap<String, Vec<u8>>> {
    fn walk(root: &Path, folder: &Path, files: &mut BTreeMap<String, Vec<u8>>) -> TestResult {
        for entry in fs::read_dir(folder)? {
            let entry = entry?;
            let path = entry.path();
            if entry.file_name() == ".git" {
                continue;
            }
            if entry.file_type()?.is_dir() {
                walk(root, &path, files)?;
            } else {
                let relative = path.strip_prefix(root)?.to_string_lossy().into_owned();
                files.insert(relative, fs::read(&path)?);
            }
        }
        Ok(())
    }
    let mut files = BTreeMap::new();
    walk(root, root, &mut files)?;
    Ok(files)
}

fn paths(tree: &BTreeMap<String, Vec<u8>>) -> Vec<&str> {
    tree.keys().map(String::as_str).collect()
}

fn clone() -> TestResult<(tempfile::TempDir, PathBuf)> {
    let parent = tempfile::tempdir()?;
    let root = parent.path().join("team-plugins");
    fs::create_dir_all(root.join(".git"))?;
    Ok((parent, root))
}

fn bundle(root: &Path) -> TestResult {
    apply(&create_bundle(root, "team-plugins", "Team")?)?;
    Ok(())
}

fn publish(root: &Path, name: &str, files: &[SkillFile]) -> TestResult<PublishPlan> {
    let plan = plan_publish(
        root,
        &layout_of(root)?,
        name,
        files,
        None,
        OnChangedThere::Refuse,
    )?;
    apply(&plan)?;
    Ok(plan)
}

const BUNDLE_FILES: [&str; 7] = [
    ".agents/plugins/marketplace.json",
    ".claude-plugin/marketplace.json",
    ".claude-plugin/plugin.json",
    ".codex-plugin/plugin.json",
    ".cursor-plugin/marketplace.json",
    ".cursor-plugin/plugin.json",
    "package.json",
];

#[test]
fn a_new_bundle_writes_exactly_the_planned_files() -> TestResult {
    let (_parent, root) = clone()?;
    let plan = create_bundle(&root, "team-plugins", "Team")?;
    assert_eq!(plan.skill_path(), None);
    let written = apply(&plan)?;
    assert_eq!(written.len(), 7);

    let files = tree(&root)?;
    assert_eq!(paths(&files), BUNDLE_FILES);
    let at = |path: &str| json_at(&root.join(path));
    assert_eq!(
        at(".claude-plugin/marketplace.json")?,
        json!({"name": "team-plugins", "owner": {"name": "Team"},
               "plugins": [{"name": "team-plugins", "source": "./"}]})
    );
    assert_eq!(
        at(".claude-plugin/plugin.json")?,
        json!({"name": "team-plugins", "version": "1.0.0"})
    );
    assert_eq!(
        at(".agents/plugins/marketplace.json")?,
        json!({"name": "team-plugins", "interface": {"displayName": "team-plugins"},
               "plugins": [{"name": "team-plugins",
                            "source": {"source": "url", "url": "./"},
                            "policy": {"installation": "AVAILABLE",
                                       "authentication": "ON_INSTALL"},
                            "category": "Productivity"}]})
    );
    assert_eq!(
        at(".codex-plugin/plugin.json")?,
        json!({"name": "team-plugins", "version": "1.0.0", "skills": "./skills/"})
    );
    assert_eq!(
        at(".cursor-plugin/marketplace.json")?,
        json!({"name": "team-plugins", "plugins": [{"name": "team-plugins", "source": "./"}]})
    );
    assert_eq!(
        at(".cursor-plugin/plugin.json")?,
        json!({"name": "team-plugins", "version": "1.0.0", "skills": "./skills/"})
    );
    assert_eq!(
        at("package.json")?,
        json!({"name": "team-plugins", "version": "1.0.0", "private": true,
               "keywords": ["pi-package"], "pi": {"skills": ["./skills"]}})
    );
    assert!(files.values().all(|bytes| bytes.ends_with(b"}\n")));
    assert_eq!(
        layout_of(&root)?,
        Layout::Bundle {
            plugin: "team-plugins".into()
        }
    );
    Ok(())
}

#[test]
fn an_existing_package_json_is_left_alone() -> TestResult {
    let (_parent, root) = clone()?;
    write(&root.join("package.json"), "{\"name\": \"theirs\"}")?;
    let plan = create_bundle(&root, "team-plugins", "")?;
    assert!(plan.writes().all(|path| path != Path::new("package.json")));
    apply(&plan)?;
    assert_eq!(
        fs::read_to_string(root.join("package.json"))?,
        "{\"name\": \"theirs\"}"
    );
    assert_eq!(
        json_at(&root.join(".claude-plugin/marketplace.json"))?["owner"]["name"],
        "team-plugins",
        "no owner falls back to the name"
    );

    let _published = publish(&root, "pr-review", &skill("pr-review"))?;
    assert_eq!(
        fs::read_to_string(root.join("package.json"))?,
        "{\"name\": \"theirs\"}",
        "a package.json that is not a Pi package keeps its version"
    );
    Ok(())
}

#[test]
fn a_bundle_is_not_made_over_other_files_or_a_catalog() -> TestResult {
    let (_parent, root) = clone()?;
    write(&root.join(".cursor-plugin/plugin.json"), "{}")?;
    let refused = create_bundle(&root, "team-plugins", "Team");
    assert!(
        matches!(&refused, Err(PublishError::Taken(path)) if path.ends_with(".cursor-plugin/plugin.json")),
        "{refused:?}"
    );
    assert_eq!(paths(&tree(&root)?), [".cursor-plugin/plugin.json"]);

    let (_parent, root) = clone()?;
    bundle(&root)?;
    assert!(matches!(
        create_bundle(&root, "team-plugins", "Team"),
        Err(PublishError::AlreadyAMarketplace)
    ));
    assert!(matches!(
        create_bundle(&root, "Team Plugins", "Team"),
        Err(PublishError::NotAPlainName(_))
    ));
    let (_parent, root) = clone()?;
    assert!(matches!(
        create_bundle(&root, "claude-plugins-official", "Team"),
        Err(PublishError::ReservedName(_))
    ));
    Ok(())
}

#[test]
fn publishing_into_a_bundle_writes_the_skill_and_raises_every_version() -> TestResult {
    let (_parent, root) = clone()?;
    bundle(&root)?;
    let before = tree(&root)?;

    let plan = publish(&root, "pr-review", &skill("pr-review"))?;
    assert_eq!(plan.skill_path(), Some(Path::new("skills/pr-review")));
    assert_eq!(
        plan.files_digest(),
        folder_digest(&root.join("skills/pr-review"))?.as_ref(),
        "the plan's digest is the folder's as written"
    );
    let after = tree(&root)?;
    let changed: Vec<&str> = after
        .iter()
        .filter(|(path, bytes)| before.get(*path) != Some(*bytes))
        .map(|(path, _)| path.as_str())
        .collect();
    assert_eq!(
        changed,
        [
            ".claude-plugin/plugin.json",
            ".codex-plugin/plugin.json",
            ".cursor-plugin/plugin.json",
            "package.json",
            "skills/pr-review/SKILL.md",
        ]
    );
    for manifest in [
        ".claude-plugin/plugin.json",
        ".codex-plugin/plugin.json",
        ".cursor-plugin/plugin.json",
        "package.json",
    ] {
        assert_eq!(
            json_at(&root.join(manifest))?["version"],
            "1.0.1",
            "{manifest}"
        );
    }
    assert_eq!(
        json_at(&root.join(".codex-plugin/plugin.json"))?["skills"],
        "./skills/",
        "only the version changes"
    );

    let before = tree(&root)?;
    let _published = publish(&root, "notes", &skill("notes"))?;
    let after = tree(&root)?;
    let changed: Vec<&str> = after
        .iter()
        .filter(|(path, bytes)| before.get(*path) != Some(*bytes))
        .map(|(path, _)| path.as_str())
        .collect();
    assert_eq!(
        changed,
        [
            ".claude-plugin/plugin.json",
            ".codex-plugin/plugin.json",
            ".cursor-plugin/plugin.json",
            "package.json",
            "skills/notes/SKILL.md",
        ],
        "a second Skill changes only its own folder and the versions"
    );
    assert_eq!(
        json_at(&root.join(".claude-plugin/plugin.json"))?["version"],
        "1.0.2"
    );
    for catalog in [
        ".claude-plugin/marketplace.json",
        ".agents/plugins/marketplace.json",
        ".cursor-plugin/marketplace.json",
    ] {
        assert_eq!(before.get(catalog), after.get(catalog), "{catalog}");
    }
    Ok(())
}

#[test]
fn publishing_the_same_skill_again_writes_nothing() -> TestResult {
    let (_parent, root) = clone()?;
    bundle(&root)?;
    let first = publish(&root, "pr-review", &skill("pr-review"))?;
    let again = plan_publish(
        &root,
        &layout_of(&root)?,
        "pr-review",
        &skill("pr-review"),
        first.files_digest(),
        OnChangedThere::Refuse,
    )?;
    assert!(again.is_empty(), "{again:?}");
    let unrecorded = plan_publish(
        &root,
        &layout_of(&root)?,
        "pr-review",
        &skill("pr-review"),
        None,
        OnChangedThere::Refuse,
    )?;
    assert!(
        unrecorded.is_empty(),
        "the same bytes count as published even with no record of it"
    );
    Ok(())
}

#[test]
fn an_update_removes_a_file_the_skill_no_longer_has() -> TestResult {
    let (_parent, root) = clone()?;
    bundle(&root)?;
    let mut files = skill("pr-review");
    files.push(SkillFile {
        relative_path: "scripts/run.sh".into(),
        content: b"#!/bin/sh\n".to_vec(),
        executable: true,
    });
    files.push(SkillFile {
        relative_path: "assets/logo.png".into(),
        content: vec![0x89, b'P', b'N', b'G', 0, 0xff],
        executable: false,
    });
    let first = publish(&root, "pr-review", &files)?;
    let folder = root.join("skills/pr-review");
    assert_eq!(
        fs::read(folder.join("assets/logo.png"))?,
        [0x89, b'P', b'N', b'G', 0, 0xff],
        "binary files are published as bytes"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            fs::metadata(folder.join("scripts/run.sh"))?
                .permissions()
                .mode()
                & 0o111,
            0o111
        );
    }
    assert_eq!(folder_digest(&folder)?.as_ref(), first.files_digest());

    let mut updated = skill("pr-review");
    updated[0].content.extend_from_slice(b"\nMore.\n");
    updated.push(files[2].clone());
    let plan = plan_publish(
        &root,
        &layout_of(&root)?,
        "pr-review",
        &updated,
        first.files_digest(),
        OnChangedThere::Refuse,
    )?;
    assert_eq!(
        plan.removals(),
        [PathBuf::from("skills/pr-review/scripts/run.sh")]
    );
    assert_eq!(
        plan.writes().collect::<Vec<_>>(),
        [
            Path::new("skills/pr-review/SKILL.md"),
            Path::new(".claude-plugin/plugin.json"),
            Path::new(".codex-plugin/plugin.json"),
            Path::new(".cursor-plugin/plugin.json"),
            Path::new("package.json"),
        ],
        "an unchanged file is not written again"
    );
    apply(&plan)?;
    assert!(!folder.join("scripts/run.sh").exists());
    assert_eq!(folder_digest(&folder)?.as_ref(), plan.files_digest());
    Ok(())
}

#[test]
fn an_update_keeps_a_file_and_a_folder_renamed_in_letter_case_only() -> TestResult {
    let (_parent, root) = clone()?;
    bundle(&root)?;
    let with = |paths: [&str; 2]| {
        let mut files = skill("pr-review");
        files.extend(paths.map(|path| skill_file(path, path)));
        files
    };
    let first = publish(&root, "pr-review", &with(["API.md", "Reference/notes.md"]))?;

    let plan = plan_publish(
        &root,
        &layout_of(&root)?,
        "pr-review",
        &with(["api.md", "reference/notes.md"]),
        first.files_digest(),
        OnChangedThere::Refuse,
    )?;
    apply(&plan)?;

    let folder = root.join("skills/pr-review");
    assert_eq!(fs::read_to_string(folder.join("api.md"))?, "api.md");
    assert_eq!(
        fs::read_to_string(folder.join("reference/notes.md"))?,
        "reference/notes.md"
    );
    assert_eq!(folder_digest(&folder)?.as_ref(), plan.files_digest());
    Ok(())
}

#[test]
fn a_folder_changed_in_the_marketplace_is_refused_unless_replaced() -> TestResult {
    let (_parent, root) = clone()?;
    bundle(&root)?;
    let first = publish(&root, "pr-review", &skill("pr-review"))?;
    let entry = root.join("skills/pr-review/SKILL.md");
    fs::write(&entry, "# Edited by a teammate\n")?;
    let before = tree(&root)?;

    let mut updated = skill("pr-review");
    updated[0].content.extend_from_slice(b"\nMine.\n");
    let refused = plan_publish(
        &root,
        &layout_of(&root)?,
        "pr-review",
        &updated,
        first.files_digest(),
        OnChangedThere::Refuse,
    );
    assert!(
        matches!(&refused, Err(PublishError::ChangedThere(path)) if *path == root.join("skills/pr-review")),
        "{refused:?}"
    );
    assert_eq!(tree(&root)?, before, "nothing was written");

    let replaced = plan_publish(
        &root,
        &layout_of(&root)?,
        "pr-review",
        &updated,
        first.files_digest(),
        OnChangedThere::Replace,
    )?;
    apply(&replaced)?;
    assert_eq!(fs::read(&entry)?, updated[0].content);
    Ok(())
}

#[test]
fn someone_elses_skill_of_the_same_name_is_changed_there() -> TestResult {
    let (_parent, root) = clone()?;
    bundle(&root)?;
    write(&root.join("skills/pr-review/SKILL.md"), "# Theirs\n")?;
    let refused = plan_publish(
        &root,
        &layout_of(&root)?,
        "pr-review",
        &skill("pr-review"),
        None,
        OnChangedThere::Refuse,
    );
    assert!(
        matches!(refused, Err(PublishError::ChangedThere(_))),
        "{refused:?}"
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_linked_skill_folder_and_escaping_paths_are_refused_before_any_write() -> TestResult {
    let (_parent, root) = clone()?;
    bundle(&root)?;
    let before = tree(&root)?;
    let outside = tempfile::tempdir()?;
    std::os::unix::fs::symlink(outside.path(), root.join("skills"))?;
    let refused = plan_publish(
        &root,
        &layout_of(&root)?,
        "pr-review",
        &skill("pr-review"),
        None,
        OnChangedThere::Refuse,
    );
    assert!(
        matches!(&refused, Err(PublishError::Linked(path)) if *path == root.join("skills")),
        "{refused:?}"
    );
    fs::remove_file(root.join("skills"))?;
    fs::create_dir(root.join("skills"))?;
    std::os::unix::fs::symlink(outside.path(), root.join("skills/pr-review"))?;
    assert!(matches!(
        plan_publish(
            &root,
            &layout_of(&root)?,
            "pr-review",
            &skill("pr-review"),
            None,
            OnChangedThere::Refuse,
        ),
        Err(PublishError::Linked(_))
    ));
    fs::remove_file(root.join("skills/pr-review"))?;

    let mut escaping = skill("pr-review");
    escaping.push(skill_file("../../outside.md", "x"));
    let refused = plan_publish(
        &root,
        &layout_of(&root)?,
        "pr-review",
        &escaping,
        None,
        OnChangedThere::Refuse,
    );
    assert!(
        matches!(
            &refused,
            Err(PublishError::Write(HarnessError::UnsafeRelativePath(path)))
                if path == "../../outside.md"
        ),
        "{refused:?}"
    );
    for name in ["../escape", "Pr Review", ".hidden", ""] {
        assert!(
            matches!(
                plan_publish(
                    &root,
                    &layout_of(&root)?,
                    name,
                    &skill("x"),
                    None,
                    OnChangedThere::Refuse
                ),
                Err(PublishError::NotAPlainName(_))
            ),
            "{name:?}"
        );
    }
    let mut after = tree(&root)?;
    after.retain(|path, _| !path.starts_with("skills"));
    assert_eq!(after, before, "nothing was written");
    assert_eq!(fs::read_dir(outside.path())?.count(), 0);
    Ok(())
}

#[test]
fn a_broken_manifest_stops_the_publish_before_any_write() -> TestResult {
    let (_parent, root) = clone()?;
    bundle(&root)?;
    fs::write(root.join(".cursor-plugin/plugin.json"), "not json")?;
    assert!(matches!(layout_of(&root)?, Layout::Bundle { .. }));
    let refused = plan_publish(
        &root,
        &layout_of(&root)?,
        "pr-review",
        &skill("pr-review"),
        None,
        OnChangedThere::Refuse,
    );
    assert!(
        matches!(&refused, Err(PublishError::Unreadable(path)) if path.ends_with(".cursor-plugin/plugin.json")),
        "{refused:?}"
    );
    fs::write(
        root.join(".cursor-plugin/plugin.json"),
        r#"{"name": "team-plugins", "version": "next"}"#,
    )?;
    let refused = plan_publish(
        &root,
        &layout_of(&root)?,
        "pr-review",
        &skill("pr-review"),
        None,
        OnChangedThere::Refuse,
    );
    assert!(
        matches!(refused, Err(PublishError::VersionUnreadable(_))),
        "{refused:?}"
    );
    assert!(!root.join("skills").exists());
    Ok(())
}

#[test]
fn each_layout_is_detected() -> TestResult {
    let parent = tempfile::tempdir()?;
    let empty = parent.path().join("empty");
    fs::create_dir(&empty)?;
    assert_eq!(layout_of(&empty)?, Layout::None);
    let (_clone_parent, root) = clone()?;
    assert_eq!(layout_of(&root)?, Layout::None);
    let plain = parent.path().join("documents");
    write(&plain.join("notes.txt"), "x")?;
    assert!(matches!(layout_of(&plain)?, Layout::Unsupported(_)));

    // A bundle in each source form, through any one catalog.
    for (folder, catalog) in [
        (
            ".claude-plugin",
            r#"{"name": "k", "plugins": [{"name": "k", "source": "./"}]}"#,
        ),
        (
            ".claude-plugin",
            r#"{"name": "k", "plugins": [{"name": "k", "source": "."}]}"#,
        ),
        (
            ".agents/plugins",
            r#"{"name": "k", "plugins": [{"name": "k", "source": {"source": "url", "url": "./"}}]}"#,
        ),
        (
            ".agents/plugins",
            r#"{"name": "k", "plugins": [{"name": "k", "source": {"source": "local", "path": "./"}}]}"#,
        ),
        (
            ".cursor-plugin",
            r#"{"name": "k", "plugins": [{"name": "k", "source": "./"}]}"#,
        ),
    ] {
        let (_parent, root) = clone()?;
        write(&root.join(folder).join("marketplace.json"), catalog)?;
        assert_eq!(
            layout_of(&root)?,
            Layout::Bundle { plugin: "k".into() },
            "{catalog}"
        );
    }

    // Plugins in folders, as `./plugins/x`, a Codex local path, or a bare name under
    // pluginRoot.
    let (_parent, root) = clone()?;
    write(
        &root.join(".claude-plugin/marketplace.json"),
        r#"{"name": "t", "metadata": {"pluginRoot": "./plugins"},
            "plugins": [{"name": "a", "source": "./plugins/a"}, {"name": "b", "source": "b"}]}"#,
    )?;
    write(
        &root.join(".agents/plugins/marketplace.json"),
        r#"{"name": "t", "plugins": [{"name": "a", "source": {"source": "local", "path": "./plugins/a"}}]}"#,
    )?;
    assert_eq!(
        layout_of(&root)?,
        Layout::PluginPerFolder {
            root: "plugins".into()
        }
    );

    for (reason, catalog) in [
        (
            "remote",
            r#"{"name": "t", "plugins": [{"name": "a", "source": {"source": "github", "repo": "a/b"}}]}"#,
        ),
        (
            "two folders",
            r#"{"name": "t", "plugins": [{"name": "a", "source": "./plugins/a"},
                                        {"name": "b", "source": "./tools/b"}]}"#,
        ),
        (
            "a mix",
            r#"{"name": "t", "plugins": [{"name": "a", "source": "./"},
                                        {"name": "b", "source": "./plugins/b"}]}"#,
        ),
        ("not an object", "[]"),
        ("no plugins", r#"{"name": "t"}"#),
    ] {
        let (_parent, root) = clone()?;
        write(&root.join(".claude-plugin/marketplace.json"), catalog)?;
        assert!(
            matches!(layout_of(&root)?, Layout::Unsupported(_)),
            "{reason}"
        );
    }

    let (_parent, root) = clone()?;
    write(
        &root.join(".claude-plugin/marketplace.json"),
        r#"{"name": "k", "plugins": [{"name": "k", "source": "./"}]}"#,
    )?;
    write(
        &root.join(".cursor-plugin/marketplace.json"),
        r#"{"name": "k", "plugins": [{"name": "other", "source": "./"}]}"#,
    )?;
    assert!(
        matches!(layout_of(&root)?, Layout::Unsupported(_)),
        "catalogs that disagree"
    );

    let (_parent, root) = clone()?;
    let mut over_one_mib = String::from(r#"{"name": "k", "plugins": [], "pad": ""#);
    over_one_mib.push_str(&"x".repeat(1024 * 1024));
    over_one_mib.push_str("\"}");
    write(&root.join(".claude-plugin/marketplace.json"), &over_one_mib)?;
    assert!(matches!(layout_of(&root)?, Layout::Unsupported(_)));
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_catalog_is_never_read_through_a_link() -> TestResult {
    let (_parent, root) = clone()?;
    let elsewhere = tempfile::tempdir()?;
    write(
        &elsewhere.path().join("marketplace.json"),
        r#"{"name": "k", "plugins": [{"name": "k", "source": "./"}]}"#,
    )?;
    std::os::unix::fs::symlink(elsewhere.path(), root.join(".claude-plugin"))?;
    assert!(matches!(layout_of(&root)?, Layout::Unsupported(_)));
    Ok(())
}

#[test]
fn a_plugin_per_folder_marketplace_gets_a_plugin_folder_and_catalog_entries() -> TestResult {
    let (_parent, root) = clone()?;
    let claude = root.join(".claude-plugin/marketplace.json");
    write(
        &claude,
        r#"{"name": "acme", "owner": {"name": "Acme"},
            "plugins": [{"name": "deploy", "source": "./plugins/deploy"}]}"#,
    )?;
    let codex = root.join(".agents/plugins/marketplace.json");
    write(
        &codex,
        r#"{"name": "acme", "plugins": [{"name": "deploy",
            "source": {"source": "local", "path": "./plugins/deploy"}}]}"#,
    )?;
    let written = publish(&root, "pr-review", &skill("pr-review"))?;
    assert_eq!(
        written.skill_path(),
        Some(Path::new("plugins/pr-review/skills/pr-review"))
    );
    assert_eq!(
        paths(&tree(&root)?),
        [
            ".agents/plugins/marketplace.json",
            ".claude-plugin/marketplace.json",
            "plugins/pr-review/.claude-plugin/plugin.json",
            "plugins/pr-review/.codex-plugin/plugin.json",
            "plugins/pr-review/skills/pr-review/SKILL.md",
        ],
        "no Cursor catalog is added to someone else's repository"
    );
    assert_eq!(
        json_at(&root.join("plugins/pr-review/.codex-plugin/plugin.json"))?,
        json!({"name": "pr-review", "skills": "./skills/", "version": "1.0.0"})
    );
    let claude_catalog = json_at(&claude)?;
    assert_eq!(claude_catalog["owner"]["name"], "Acme");
    assert_eq!(
        claude_catalog["plugins"][1],
        json!({"name": "pr-review", "source": "./plugins/pr-review"})
    );
    assert_eq!(
        json_at(&codex)?["plugins"][1]["source"],
        json!({"source": "local", "path": "./plugins/pr-review"})
    );

    let mut updated = skill("pr-review");
    updated[0].content.extend_from_slice(b"\nMore.\n");
    let plan = plan_publish(
        &root,
        &layout_of(&root)?,
        "pr-review",
        &updated,
        written.files_digest(),
        OnChangedThere::Refuse,
    )?;
    apply(&plan)?;
    assert_eq!(
        json_at(&root.join("plugins/pr-review/.claude-plugin/plugin.json"))?["version"],
        "1.0.1",
        "an update raises the plugin's versions"
    );
    assert_eq!(
        json_at(&claude)?["plugins"].as_array().map(Vec::len),
        Some(2),
        "an update lists the plugin once"
    );
    Ok(())
}

#[test]
fn a_catalog_of_bare_names_gets_a_bare_name() -> TestResult {
    let (_parent, root) = clone()?;
    let claude = root.join(".claude-plugin/marketplace.json");
    write(
        &claude,
        r#"{"name": "acme", "metadata": {"pluginRoot": "./plugins"},
            "plugins": [{"name": "deploy", "source": "deploy"}]}"#,
    )?;
    let _published = publish(&root, "pr-review", &skill("pr-review"))?;
    assert_eq!(
        json_at(&claude)?["plugins"][1],
        json!({"name": "pr-review", "source": "pr-review"})
    );
    Ok(())
}

#[test]
fn a_folder_without_a_catalog_is_not_published_into() -> TestResult {
    let (_parent, root) = clone()?;
    let refused = plan_publish(
        &root,
        &layout_of(&root)?,
        "pr-review",
        &skill("pr-review"),
        None,
        OnChangedThere::Refuse,
    );
    assert!(matches!(refused, Err(PublishError::NotAMarketplace)));
    assert!(matches!(
        plan_publish(
            &root,
            &Layout::Unsupported("why".into()),
            "pr-review",
            &skill("pr-review"),
            None,
            OnChangedThere::Refuse,
        ),
        Err(PublishError::Unsupported(reason)) if reason == "why"
    ));
    Ok(())
}

#[test]
fn only_an_empty_folder_or_a_skills_only_repository_may_become_a_marketplace() -> TestResult {
    let parent = tempfile::tempdir()?;
    let empty = parent.path().join("empty");
    fs::create_dir(&empty)?;
    fs::write(empty.join(".DS_Store"), "")?;
    assert!(can_make_marketplace(&empty)?);

    let (_clone_parent, root) = clone()?;
    for (path, content) in [
        ("README.md", "# Team\n"),
        ("LICENSE", "MIT\n"),
        (".gitignore", ".DS_Store\n"),
        (".github/workflows/check.yml", "on: push\n"),
        ("skills/pr-review/SKILL.md", "---\nname: pr-review\n---\n"),
    ] {
        write(&root.join(path), content)?;
    }
    assert!(can_make_marketplace(&root)?);

    write(&root.join("src/main.rs"), "fn main() {}\n")?;
    assert!(
        !can_make_marketplace(&root)?,
        "a repository with other code"
    );

    let loose = parent.path().join("loose");
    write(&loose.join("README.md"), "# Not a repository\n")?;
    assert!(
        !can_make_marketplace(&loose)?,
        "a non-empty folder must be a repository"
    );
    Ok(())
}

fn git(repository: &Path, args: &[&str]) -> TestResult {
    let status = std::process::Command::new("git")
        .args([
            "-c",
            "user.name=Kitling Test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(repository)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("git {args:?} failed: {status}").into())
    }
}

#[test]
fn git_status_lists_a_new_skill_folder_including_untracked_files() -> TestResult {
    let parent = tempfile::tempdir()?;
    let root = parent.path().join("team-plugins");
    fs::create_dir(&root)?;
    git(&root, &["init", "--quiet"])?;
    bundle(&root)?;
    git(&root, &["add", "."])?;
    git(&root, &["commit", "--quiet", "-m", "Start"])?;
    assert_eq!(git_status_of(&root, Path::new("skills/pr-review")), []);

    let _published = publish(&root, "pr-review", &skill("pr-review"))?;
    let changes = git_status_of(&root, Path::new("skills/pr-review"));
    assert_eq!(
        changes,
        [ProjectChange {
            path: "skills/pr-review/SKILL.md".into(),
            kind: domain::library::ProjectChangeKind::Changed,
        }],
        "an untracked file is waiting to be committed"
    );
    Ok(())
}

#[test]
fn origin_identity_is_the_normalised_remote() -> TestResult {
    let parent = tempfile::tempdir()?;
    let root = parent.path().join("team-plugins");
    fs::create_dir(&root)?;
    git(&root, &["init", "--quiet"])?;
    assert_eq!(origin_identity(&root), None);
    git(
        &root,
        &[
            "remote",
            "add",
            "origin",
            "https://GitHub.com/acme/team-plugins.git",
        ],
    )?;
    assert_eq!(
        origin_identity(&root).as_deref(),
        Some("github.com/acme/team-plugins")
    );
    Ok(())
}
