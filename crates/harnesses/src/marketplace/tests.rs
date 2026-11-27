use super::catalog::*;
use super::plugin::*;
use super::{CatalogError, MAX_CATALOG_BYTES};
use domain::harness::HarnessId;
use domain::resource::ResourceKind;
use domain::upstream::{
    CommitId, GitReference, PluginDefinition, ProposedSource, UpstreamFile, UpstreamName,
    UpstreamPath, UpstreamSnapshot,
};
use engine::marketplace::*;

/// A Claude Code marketplace as the Claude Code docs show it: a relative plugin, a GitHub
/// plugin pinned to a commit, a `git-subdir` plugin, and package-manager sources.
const CLAUDE_CATALOG: &str = r#"{
  "name": "acme-plugins",
  "owner": { "name": "Acme" },
  "metadata": { "description": "Acme tools", "pluginRoot": "./plugins" },
  "plugins": [
    { "name": "release-tools", "source": "./plugins/release-tools",
      "description": "Release notes and tags", "version": "1.2.0" },
    { "name": "bare", "source": "bare" },
    { "name": "formatter", "source": { "source": "github", "repo": "acme/formatter",
      "ref": "v2", "sha": "a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5d6e7f8a9b0" } },
    { "name": "mono", "source": { "source": "git-subdir",
      "url": "https://gitlab.example.com/acme/monorepo.git", "path": "tools/mono" } },
    { "name": "from-npm", "source": { "source": "npm", "package": "@acme/x" } },
    { "name": "from-pip", "source": { "source": "pip", "package": "acme-x" } },
    { "name": "zip", "source": { "source": "archive", "url": "https://x.example/x.zip" } },
    { "name": "escape", "source": "./../outside" },
    { "name": "insecure", "source": { "source": "url", "url": "http://x.example/a/b.git" } },
    { "name": "local-file", "source": { "source": "url", "url": "file:///etc/x" } },
    { "name": "bad name!", "source": "./x" },
    { "name": "release-tools", "source": "./again" }
  ]
}"#;

/// A Codex marketplace as the Codex docs show it.
const CODEX_CATALOG: &str = r#"{
  "name": "local-example-plugins",
  "interface": { "displayName": "Example plugins" },
  "plugins": [
    { "name": "my-plugin", "source": { "source": "local", "path": "./plugins/my-plugin" },
      "policy": { "installation": "AVAILABLE", "authentication": "ON_INSTALL" },
      "category": "Productivity" },
    { "name": "remote-helper", "source": { "source": "git-subdir",
      "url": "https://github.com/example/codex-plugins.git", "path": "./plugins/remote-helper",
      "ref": "main" } },
    { "name": "npm-helper", "source": { "source": "npm", "package": "@example/codex-plugin" } }
  ]
}"#;

fn file(path: &str, content: &str) -> UpstreamFile {
    UpstreamFile {
        path: path.into(),
        content: content.as_bytes().to_vec(),
        executable: false,
    }
}

fn path(value: &str) -> UpstreamPath {
    UpstreamPath::parse(value).unwrap_or_else(|error| panic!("{value}: {error}"))
}

fn name(value: &str) -> UpstreamName {
    UpstreamName::parse(value).unwrap_or_else(|error| panic!("{value}: {error}"))
}

#[test]
fn a_claude_code_catalog_reads_every_source_form() -> Result<(), CatalogError> {
    let catalog = parse_catalog(CLAUDE_CATALOG.as_bytes(), "github.com/acme/plugins")?;
    assert_eq!(catalog.name, "acme-plugins");
    assert!(catalog.flags.is_empty());
    assert_eq!(
        catalog.unreadable, 2,
        "a bad name and a repeated name are left out"
    );
    let source = |plugin: &str| {
        catalog
            .plugin(&name(plugin))
            .map(|entry| entry.source.clone())
    };
    assert_eq!(
        source("release-tools"),
        Some(PluginSource::Folder(Some(path("plugins/release-tools"))))
    );
    let release = catalog.plugin(&name("release-tools"));
    assert_eq!(
        release.and_then(|entry| entry.version.as_deref()),
        Some("1.2.0")
    );
    assert_eq!(
        source("bare"),
        Some(PluginSource::Folder(Some(path("plugins/bare")))),
        "a bare name resolves under pluginRoot"
    );
    let Some(PluginSource::Repository(formatter)) = source("formatter") else {
        panic!("a GitHub source is a repository");
    };
    assert_eq!(formatter.url.as_str(), "https://github.com/acme/formatter");
    assert_eq!(
        formatter.reference.as_ref().map(GitReference::as_str),
        Some("a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5d6e7f8a9b0"),
        "the commit pins over the tag"
    );
    let Some(PluginSource::Repository(mono)) = source("mono") else {
        panic!("a git-subdir source is a repository");
    };
    assert_eq!(mono.url.identity(), "gitlab.example.com/acme/monorepo");
    assert_eq!(mono.path, Some(path("tools/mono")));
    assert_eq!(
        source("from-npm"),
        Some(PluginSource::NotImported("npm package"))
    );
    assert_eq!(
        source("from-pip"),
        Some(PluginSource::NotImported("pip package"))
    );
    assert_eq!(
        source("zip"),
        Some(PluginSource::NotImported("zip download"))
    );
    for refused in ["escape", "insecure", "local-file"] {
        assert!(
            matches!(source(refused), Some(PluginSource::Refused(_))),
            "{refused}: {:?}",
            source(refused)
        );
    }
    Ok(())
}

#[test]
fn a_codex_catalog_reads_local_and_git_sources() -> Result<(), CatalogError> {
    let catalog = parse_catalog(CODEX_CATALOG.as_bytes(), "github.com/example/plugins")?;
    assert_eq!(catalog.plugins.len(), 3);
    let plugin = catalog.plugin(&name("my-plugin"));
    assert_eq!(
        plugin.map(|entry| entry.source.clone()),
        Some(PluginSource::Folder(Some(path("plugins/my-plugin"))))
    );
    assert_eq!(
        plugin.and_then(|entry| entry.category.as_deref()),
        Some("Productivity")
    );
    let Some(PluginSource::Repository(remote)) = catalog
        .plugin(&name("remote-helper"))
        .map(|entry| entry.source.clone())
    else {
        panic!("a git-subdir source is a repository");
    };
    assert_eq!(remote.path, Some(path("plugins/remote-helper")));
    assert_eq!(
        remote.reference.as_ref().map(GitReference::as_str),
        Some("main")
    );
    assert_eq!(
        catalog
            .plugin(&name("npm-helper"))
            .map(|entry| entry.source.clone()),
        Some(PluginSource::NotImported("npm package")),
        "an npm plugin source is Not imported"
    );
    Ok(())
}

#[test]
fn an_oversized_catalog_is_refused_before_parsing() {
    let mut bytes = b"{\"plugins\": [], \"pad\": \"".to_vec();
    bytes.resize(MAX_CATALOG_BYTES + 1, b'x');
    assert_eq!(
        parse_catalog(&bytes, "github.com/acme/plugins"),
        Err(CatalogError::TooLarge)
    );
    assert!(matches!(
        parse_catalog(b"[]", "github.com/acme/plugins"),
        Err(CatalogError::Invalid(_))
    ));
}

#[test]
fn catalog_names_are_display_text() -> Result<(), CatalogError> {
    let catalog = parse_catalog(
        "{\"name\": \"acme\u{202e}\\u001b[31m\", \"plugins\": [{\"name\": \"x\", \"source\": \"./x\", \
         \"description\": \"Use \u{200b}always\"}]}"
            .as_bytes(),
        "github.com/acme/plugins",
    )?;
    assert!(!catalog.name.contains('\u{202e}') && !catalog.name.contains('\u{1b}'));
    let description = &catalog.plugins[0].description;
    assert!(!description.contains('\u{200b}'), "{description}");
    Ok(())
}

#[test]
fn a_catalog_naming_itself_after_a_known_marketplace_is_flagged() {
    assert_eq!(
        catalog_flags("claude-plugins-official", "github.com/anthrop1cs/plugins"),
        vec![
            CatalogFlag::Lookalike {
                known: "claude-plugins-official"
            },
            CatalogFlag::ClaimsOfficial
        ]
    );
    assert!(
        catalog_flags("Claude.Code.Plugins", "github.com/acme/x").contains(
            &CatalogFlag::Lookalike {
                known: "claude-code-plugins"
            }
        ),
        "another spelling of a known name"
    );
    assert!(
        catalog_flags(
            "claude-plugins-official",
            "github.com/anthropics/claude-plugins-official"
        )
        .is_empty(),
        "the known marketplace's own repository"
    );
    assert_eq!(
        catalog_flags("acme-official-tools", "github.com/acme/tools"),
        vec![CatalogFlag::ClaimsOfficial]
    );
    assert_eq!(
        catalog_flags("acme-pl\u{fc}gins", "github.com/acme/tools"),
        vec![CatalogFlag::ClaimsOfficial]
    );
    assert!(catalog_flags("acme-plugins", "github.com/acme/plugins").is_empty());
}

#[test]
fn a_plugin_location_is_a_catalog_folder_or_its_own_repository()
-> Result<(), Box<dyn std::error::Error>> {
    let catalog = ProposedSource::parse(
        "https://github.com/acme/plugins",
        Some("main"),
        Some("market"),
    )?;
    let commit = CommitId::parse(&"c".repeat(40))?;
    let here = plugin_location(
        &catalog,
        &commit,
        &PluginSource::Folder(Some(path("plugins/x"))),
    )?;
    assert_eq!(here.url, catalog.url);
    assert_eq!(
        here.reference.as_ref().map(GitReference::as_str),
        Some(commit.as_str()),
        "a folder of the catalog repository is read at the commit the catalog was read at"
    );
    assert_eq!(here.path, Some(path("market/plugins/x")));
    let other = ProposedSource::parse("https://gitlab.example.com/a/b", None, None)?;
    assert_eq!(
        plugin_location(&catalog, &commit, &PluginSource::Repository(other.clone()))?,
        other
    );
    assert!(plugin_location(&catalog, &commit, &PluginSource::NotImported("npm package")).is_err());
    Ok(())
}

#[test]
fn a_plugin_with_hooks_imports_its_skills_and_reports_the_hooks() -> Result<(), CatalogError> {
    let contents = plugin_contents(
        &[
            file(
                ".claude-plugin/plugin.json",
                r#"{"name": "release-tools", "version": "1.2.0"}"#,
            ),
            file(
                "skills/notes/SKILL.md",
                "---\nname: notes\ndescription: d\n---\n",
            ),
            file("skills/notes/scripts/run.sh", "#!/bin/sh\n"),
            file(
                "skills/tags/SKILL.md",
                "---\nname: tags\ndescription: d\n---\n",
            ),
            file("agents/reviewer.md", "---\nname: reviewer\n---\nReview."),
            file("commands/status.md", "Show status."),
            file("commands/nested/ignored.md", "Not a flat command."),
            file("hooks/hooks.json", "{\"hooks\": {}}"),
            file(".mcp.json", "{\"mcpServers\": {}}"),
            file("settings.json", "{}"),
            file("bin/release", "#!/bin/sh\n"),
        ],
        None,
    )?;
    assert_eq!(
        contents
            .members
            .iter()
            .map(|(path, kind)| (path.as_ref().map(UpstreamPath::as_str), *kind))
            .collect::<Vec<_>>(),
        [
            (Some("agents/reviewer.md"), ResourceKind::Agent),
            (Some("commands/status.md"), ResourceKind::Command),
            (Some("skills/notes"), ResourceKind::Skill),
            (Some("skills/tags"), ResourceKind::Skill),
        ]
    );
    assert_eq!(
        contents.not_imported,
        [
            NotImported::Hooks,
            NotImported::McpServers,
            NotImported::Settings,
            NotImported::Executables
        ]
    );
    Ok(())
}

/// An agent is a Markdown file, as a command is: a manifest naming another file adds nothing.
#[test]
fn a_manifest_agent_must_be_markdown() -> Result<(), CatalogError> {
    let contents = plugin_contents(
        &[
            file(
                ".claude-plugin/plugin.json",
                r#"{"agents": ["./custom/a.md", "./custom/run.sh", "./custom/policy.yaml",
                "./custom/B.MD"]}"#,
            ),
            file("custom/a.md", "x"),
            file("custom/run.sh", "x"),
            file("custom/policy.yaml", "x"),
            file("custom/B.MD", "x"),
        ],
        None,
    )?;
    assert_eq!(
        contents.members,
        [
            (Some(path("custom/B.MD")), ResourceKind::Agent),
            (Some(path("custom/a.md")), ResourceKind::Agent),
        ]
    );
    Ok(())
}

#[test]
fn manifest_component_paths_replace_or_add_to_the_defaults() -> Result<(), CatalogError> {
    let contents = plugin_contents(
        &[
            file(
                ".claude-plugin/plugin.json",
                r#"{"name": "x", "skills": ["./extra/"], "agents": ["./custom/a.md"],
                "commands": {"about": {"content": "inline"}, "go": {"source": "./cmd/go.md"}},
                "hooks": "./config/hooks.json"}"#,
            ),
            file("skills/one/SKILL.md", "x"),
            file("extra/two/SKILL.md", "x"),
            file("agents/ignored.md", "x"),
            file("custom/a.md", "x"),
            file("cmd/go.md", "x"),
            file("commands/ignored.md", "x"),
        ],
        None,
    )?;
    assert_eq!(
        contents
            .members
            .iter()
            .map(|(path, _)| path.as_ref().map(UpstreamPath::as_str))
            .collect::<Vec<_>>(),
        [
            Some("cmd/go.md"),
            Some("custom/a.md"),
            Some("extra/two"),
            Some("skills/one")
        ]
    );
    assert_eq!(
        contents.not_imported,
        [NotImported::Hooks, NotImported::InlineCommands]
    );
    assert!(matches!(
        plugin_contents(
            &[file(".claude-plugin/plugin.json", r#"{"skills": "../up"}"#)],
            None
        ),
        Err(CatalogError::Invalid(_))
    ));
    Ok(())
}

#[test]
fn a_codex_plugin_reads_its_skills_and_reports_apps_and_mcp() -> Result<(), CatalogError> {
    let contents = plugin_contents(
        &[
            file(
                ".codex-plugin/plugin.json",
                r#"{"name": "helper", "skills": "./skills/", "apps": "./.app.json"}"#,
            ),
            file("skills/setup/SKILL.md", "x"),
            file(".app.json", "{}"),
            file(".mcp.json", "{}"),
        ],
        None,
    )?;
    assert_eq!(
        contents.members,
        [(Some(path("skills/setup")), ResourceKind::Skill)]
    );
    assert_eq!(
        contents.not_imported,
        [NotImported::McpServers, NotImported::Apps]
    );
    Ok(())
}

#[test]
fn a_root_skill_is_a_plugin_of_one_skill() -> Result<(), CatalogError> {
    let contents = plugin_contents(&[file("SKILL.md", "x"), file("notes.md", "x")], None)?;
    assert_eq!(contents.members, [(None, ResourceKind::Skill)]);
    Ok(())
}

/// A plugin that is one root skill delivers the skill's own files, never the plugin's
/// manifests, hooks, servers, settings, programs, agents, or commands; so a manifest change
/// alone (a version bump) never changes the skill.
#[test]
fn a_root_skill_leaves_out_the_plugins_components() -> Result<(), Box<dyn std::error::Error>> {
    let snapshot = |version: &str| {
        UpstreamSnapshot::new(
            CommitId::parse(&"a".repeat(40))?,
            [
                (
                    ".claude-plugin/plugin.json",
                    format!("{{\"version\": \"{version}\"}}"),
                ),
                (".codex-plugin/plugin.json", "{}".to_owned()),
                ("plugin.json", "{}".to_owned()),
                ("SKILL.md", "---\nname: one\n---\nOne.".to_owned()),
                ("scripts/run.sh", "#!/bin/sh\n".to_owned()),
                ("agents/openai.yaml", "policy: {}\n".to_owned()),
                ("agents/reviewer.md", "Review.".to_owned()),
                ("commands/status.md", "Status.".to_owned()),
                ("hooks/hooks.json", "{}".to_owned()),
                (".mcp.json", "{}".to_owned()),
                ("mcp.json", "{}".to_owned()),
                (".lsp.json", "{}".to_owned()),
                ("settings.json", "{}".to_owned()),
                ("bin/tool", "#!/bin/sh\n".to_owned()),
                ("monitors/monitors.json", "{}".to_owned()),
                ("output-styles/terse.md", "x".to_owned()),
                (".app.json", "{}".to_owned()),
            ]
            .into_iter()
            .map(|(path, content)| file(path, &content))
            .collect(),
        )
    };
    let first = snapshot("1.0.0")?;
    assert_eq!(
        plugin_contents(&first.files, None)?.members,
        [(None, ResourceKind::Skill)]
    );
    let files = member_files(&first, None);
    assert_eq!(
        files
            .iter()
            .map(|file| file.path.as_str())
            .collect::<Vec<_>>(),
        ["SKILL.md", "scripts/run.sh", "agents/openai.yaml"]
    );
    assert_eq!(member_files(&snapshot("1.0.1")?, None), files);
    Ok(())
}

/// A catalog entry that defines its plugin (`strict: false`) names its members and the parts
/// Kitling does not import; its member fields win over the plugin's own manifest.
#[test]
fn a_catalog_entry_that_defines_its_plugin_is_read_with_it() -> Result<(), CatalogError> {
    let catalog = parse_catalog(
        br#"{"name": "acme", "plugins": [
            {"name": "defined", "source": "./plugins/defined", "strict": false,
             "skills": ["./tools/"], "agents": ["./people/reviewer.md"],
             "commands": {"go": {"source": "./cmd/go.md"}, "about": {"content": "inline"}},
             "hooks": {"PreToolUse": []}, "mcpServers": {"x": {"command": "x"}}},
            {"name": "strict", "source": "./plugins/strict", "skills": ["./tools/"],
             "hooks": {"PreToolUse": []}}]}"#,
        "github.com/acme/plugins",
    )?;
    let defined = catalog
        .plugin(&name("defined"))
        .ok_or(CatalogError::Missing)?;
    assert_eq!(
        defined.declares,
        [NotImported::Hooks, NotImported::McpServers]
    );
    let definition = defined.definition.as_ref().map(PluginDefinition::as_str);
    assert!(
        definition.is_some_and(|definition| !definition.contains("inline")),
        "an inline command keeps only that it is inline: {definition:?}"
    );
    let strict = catalog
        .plugin(&name("strict"))
        .ok_or(CatalogError::Missing)?;
    assert_eq!(strict.definition, None);
    assert!(strict.declares.is_empty());

    let files = [
        file(
            ".claude-plugin/plugin.json",
            r#"{"agents": ["./other.md"]}"#,
        ),
        file("tools/format/SKILL.md", "x"),
        file("people/reviewer.md", "x"),
        file("other.md", "x"),
        file("cmd/go.md", "x"),
    ];
    let contents = plugin_contents(&files, definition)?;
    assert_eq!(
        contents.members,
        [
            (Some(path("cmd/go.md")), ResourceKind::Command),
            (Some(path("people/reviewer.md")), ResourceKind::Agent),
            (Some(path("tools/format")), ResourceKind::Skill),
        ]
    );
    assert_eq!(contents.not_imported, [NotImported::InlineCommands]);
    assert_eq!(
        plugin_contents(&files, None)?.members,
        [(Some(path("other.md")), ResourceKind::Agent)],
        "without the entry, only the plugin's own manifest counts"
    );
    Ok(())
}

/// A catalog reads at most 1,000 plugins; the rest count as unreadable.
#[test]
fn a_catalog_reads_at_most_a_thousand_plugins() -> Result<(), CatalogError> {
    let plugins = (0..MAX_CATALOG_PLUGINS + 5)
        .map(|index| format!(r#"{{"name": "p{index}", "source": "./p{index}"}}"#))
        .collect::<Vec<_>>()
        .join(",");
    let catalog = parse_catalog(
        format!(r#"{{"name": "many", "plugins": [{plugins}]}}"#).as_bytes(),
        "github.com/acme/plugins",
    )?;
    assert_eq!(catalog.plugins.len(), MAX_CATALOG_PLUGINS);
    assert_eq!(catalog.unreadable, 5);
    Ok(())
}

/// A plugin's name and display name are flagged like a catalog's, against the repository its
/// files come from; simple ASCII confusables and missing separators do not hide a claim.
#[test]
fn plugin_names_and_confusable_spellings_are_flagged() -> Result<(), CatalogError> {
    let catalog = parse_catalog(
        br#"{"name": "acme", "plugins": [
            {"name": "helper", "displayName": "Claude Official Helper", "source": "./helper"},
            {"name": "anthropic-tools", "source": "./tools"},
            {"name": "theirs", "displayName": "Anthropic tools",
             "source": {"source": "github", "repo": "anthropics/tools"}},
            {"name": "plain", "source": "./plain"}]}"#,
        "github.com/acme/plugins",
    )?;
    let flags = |plugin: &str| {
        catalog
            .plugin(&name(plugin))
            .map(|entry| entry.flags.clone())
            .unwrap_or_default()
    };
    assert_eq!(flags("helper"), [CatalogFlag::ClaimsOfficial]);
    assert_eq!(flags("anthropic-tools"), [CatalogFlag::ClaimsOfficial]);
    assert!(
        flags("theirs").is_empty(),
        "a plugin from the maker's own repository"
    );
    assert!(flags("plain").is_empty());
    for spelling in [
        "c1aude-p1ugins-0fficial",
        "claudepluginsofficial",
        "CLAUDE_PLUGINS_OFFICIAL",
    ] {
        assert!(
            catalog_flags(spelling, "github.com/acme/x").contains(&CatalogFlag::Lookalike {
                known: "claude-plugins-official"
            }),
            "{spelling}"
        );
    }
    assert_eq!(
        catalog_flags("anthropicplugins", "github.com/acme/x"),
        vec![
            CatalogFlag::Lookalike {
                known: "anthropic-plugins"
            },
            CatalogFlag::ClaimsOfficial
        ]
    );
    Ok(())
}

#[test]
fn a_skill_naming_its_plugin_folder_is_lossy_with_its_reason() {
    assert_eq!(
        lossy_reason(&[file(
            "SKILL.md",
            "Run `${CLAUDE_PLUGIN_ROOT}/scripts/x.sh`."
        )]),
        Some(LossyReason::UsesPluginFolder)
    );
    assert_eq!(
        lossy_reason(&[file("SKILL.md", "Read [the guide](../../docs/guide.md).")]),
        Some(LossyReason::UsesOutsideFiles)
    );
    assert_eq!(
        lossy_reason(&[file("SKILL.md", "Read scripts/x.sh.")]),
        None
    );
    assert_eq!(
        LossyReason::UsesPluginFolder.label(),
        "Uses files from its plugin."
    );
}

/// An owner spelled like one the user already uses, once the ASCII confusables are folded, is a
/// lookalike; the same owner in another case, or an unrelated one, is not.
#[test]
fn a_confusable_owner_is_a_lookalike() {
    use engine::marketplace::{MAKER_OWNERS, lookalike_owner};
    let known = ["acme", "anthropics"];
    assert_eq!(lookalike_owner("anthrop1cs", known), Some("anthropics"));
    assert_eq!(lookalike_owner("Anthr0pics", known), Some("anthropics"));
    assert_eq!(lookalike_owner("ac-me", known), Some("acme"));
    assert_eq!(lookalike_owner("Anthropics", known), None, "the same owner");
    assert_eq!(lookalike_owner("acme", known), None);
    assert_eq!(lookalike_owner("globex", known), None);
    assert_eq!(lookalike_owner("--", known), None);
    assert_eq!(lookalike_owner("0penai", MAKER_OWNERS), Some("openai"));
}

/// An owner one edit from a known owner, once folded, is a lookalike when both are at least four
/// characters; shorter owners are too easily one edit apart to say.
#[test]
fn an_owner_one_edit_away_is_a_lookalike() {
    use engine::marketplace::{MAKER_OWNERS, lookalike_owner};
    let known = ["acme", "anthropics", "abc"];
    assert_eq!(lookalike_owner("anthropic", known), Some("anthropics"));
    assert_eq!(lookalike_owner("anthropicss", known), Some("anthropics"));
    assert_eq!(lookalike_owner("antrhopics", known), None, "two edits");
    assert_eq!(lookalike_owner("anthrapics", known), Some("anthropics"));
    assert_eq!(lookalike_owner("acne", known), Some("acme"));
    assert_eq!(lookalike_owner("acmes", known), Some("acme"));
    assert_eq!(lookalike_owner("opena1", MAKER_OWNERS), Some("openai"));
    assert_eq!(lookalike_owner("abd", known), None, "short owners");
    assert_eq!(lookalike_owner("ab", known), None, "short owners");
    assert_eq!(lookalike_owner("acm", known), None, "under four characters");
    assert_eq!(lookalike_owner("ACME", known), None, "the same owner");
    assert_eq!(lookalike_owner("initech", known), None);
}

/// An owner that is a known owner with a word added before or after a separator is a
/// lookalike.
#[test]
fn an_owner_extending_a_known_owner_is_a_lookalike() {
    use engine::marketplace::{MAKER_OWNERS, lookalike_owner};
    assert_eq!(
        lookalike_owner("anthropics-ai", MAKER_OWNERS),
        Some("anthropics")
    );
    assert_eq!(lookalike_owner("openai-labs", MAKER_OWNERS), Some("openai"));
    assert_eq!(lookalike_owner("ai_openai", MAKER_OWNERS), Some("openai"));
    assert_eq!(
        lookalike_owner("open-ai-labs", MAKER_OWNERS),
        Some("openai")
    );
    assert_eq!(
        lookalike_owner("anthr0pics-hq", MAKER_OWNERS),
        Some("anthropics")
    );
    assert_eq!(lookalike_owner("acme-corp", ["acme"]), Some("acme"));
    assert_eq!(lookalike_owner("acmecorp", ["acme"]), None, "no separator");
    assert_eq!(lookalike_owner("my-acmes-tools", ["acme"]), None);
    assert_eq!(lookalike_owner("globex-labs", MAKER_OWNERS), None);
}

/// A short followed owner (under four characters folded) is too common a word to flag every
/// owner that adds a word to it: `aws-samples` does not imitate `aws`, nor `ai-tools` `ai`.
#[test]
fn a_short_owner_extended_with_a_word_is_not_a_lookalike() {
    use engine::marketplace::lookalike_owner;
    let known = ["aws", "ai", "go"];
    assert_eq!(lookalike_owner("aws-samples", known), None);
    assert_eq!(lookalike_owner("ai-tools", known), None);
    assert_eq!(lookalike_owner("awesome_ai", known), None);
    assert_eq!(lookalike_owner("go-kit", known), None);
    assert_eq!(
        lookalike_owner("acme-corp", ["acme"]),
        Some("acme"),
        "four characters"
    );
}

/// `rn` reads as `m` and `vv` as `w`.
#[test]
fn letter_pairs_that_read_as_one_letter_fold() {
    use engine::marketplace::lookalike_owner;
    assert_eq!(lookalike_owner("acrne", ["acme"]), Some("acme"));
    assert_eq!(lookalike_owner("vvidget", ["widget"]), Some("widget"));
    assert_eq!(lookalike_owner("rnicro", ["micro"]), Some("micro"));
    assert_eq!(lookalike_owner("widget", ["widget"]), None);
    assert_eq!(lookalike_owner("corner", ["acme"]), None);
}

/// A repository whose name holds a harness maker's owner name, outside that maker's own
/// account, is named after the maker.
#[test]
fn a_maker_name_in_another_owners_repository_is_found() {
    use engine::marketplace::maker_name_in_repository;
    assert_eq!(
        maker_name_in_repository("evil", "anthropics-skills"),
        Some("anthropics")
    );
    assert_eq!(
        maker_name_in_repository("evil", "Anthr0pics_Skills"),
        Some("anthropics")
    );
    assert_eq!(
        maker_name_in_repository("someone", "openai-official"),
        Some("openai")
    );
    assert_eq!(
        maker_name_in_repository("someone", "Open-AI_skills"),
        Some("openai"),
        "a prefix ending at a separator"
    );
    assert_eq!(
        maker_name_in_repository("evil", "anthr0pic"),
        Some("anthropics"),
        "mostly the maker's name: one edit from it"
    );
    assert_eq!(
        maker_name_in_repository("anthropics", "anthropics-skills"),
        None
    );
    assert_eq!(
        maker_name_in_repository("Anthropics", "anthropics-skills"),
        None
    );
    assert_eq!(maker_name_in_repository("openai", "skills"), None);
    assert_eq!(maker_name_in_repository("acme", "release-notes"), None);
    assert_eq!(maker_name_in_repository("acme", "anthropic-notes"), None);
}

/// A repository that only mentions a harness maker is not named after it: the maker's name
/// must be most of the repository's name, or its first word.
#[test]
fn a_repository_mentioning_a_maker_is_not_named_after_it() {
    use engine::marketplace::maker_name_in_repository;
    assert_eq!(
        maker_name_in_repository("langchain-ai", "langchain-openai"),
        None
    );
    assert_eq!(maker_name_in_repository("someone", "anthropic-sdk"), None);
    assert_eq!(
        maker_name_in_repository("someone", "skills-for-openai"),
        None
    );
    assert_eq!(maker_name_in_repository("someone", "openaiskills"), None);
    assert_eq!(
        maker_name_in_repository("someone", "awesome-anthropics"),
        None
    );
}

/// The maker owners are the owners the catalog flags trust for maker words.
#[test]
fn maker_owners_are_the_trusted_owners() {
    use engine::marketplace::MAKER_OWNERS;
    assert_eq!(MAKER_OWNERS, ["anthropics", "openai"]);
    assert!(catalog_flags("claude-tools", "github.com/anthropics/x").is_empty());
    assert!(catalog_flags("codex-tools", "github.com/openai/x").is_empty());
    assert_eq!(
        catalog_flags("claude-tools", "github.com/anthropics-ai/x"),
        [CatalogFlag::ClaimsOfficial],
        "an owner that only starts with a maker's"
    );
}

/// A bundle: the repository is its one plugin, in every harness's format, modelled on the
/// manifests obra/superpowers ships (our own names). Its catalogs are named `-dev`.
const BUNDLE_CLAUDE_CATALOG: &str = r#"{
  "name": "field-kit-dev",
  "description": "Development marketplace for field-kit",
  "owner": { "name": "Field Kit" },
  "plugins": [
    { "name": "field-kit", "description": "Core skills", "version": "2.4.1", "source": "./",
      "author": { "name": "Field Kit" } }
  ]
}"#;

const BUNDLE_CODEX_CATALOG: &str = r#"{
  "name": "field-kit-dev",
  "interface": { "displayName": "Field Kit (dev)" },
  "plugins": [
    { "name": "field-kit", "source": { "source": "url", "url": "./" },
      "policy": { "installation": "AVAILABLE", "authentication": "ON_INSTALL" },
      "category": "Coding" }
  ]
}"#;

/// The bundle's plugin files: every harness's manifest pointing at `skills/`, and the part
/// that exists only to inject a skill at session start (hooks), which Kitling does not import.
fn bundle_files() -> Vec<UpstreamFile> {
    vec![
        file(".claude-plugin/marketplace.json", BUNDLE_CLAUDE_CATALOG),
        file(
            ".claude-plugin/plugin.json",
            r#"{"name": "field-kit", "description": "Core skills", "version": "2.4.1",
               "author": {"name": "Field Kit"}, "license": "MIT"}"#,
        ),
        file(".agents/plugins/marketplace.json", BUNDLE_CODEX_CATALOG),
        file(
            ".codex-plugin/plugin.json",
            r#"{"name": "field-kit", "version": "2.4.1", "skills": "./skills/",
               "interface": {"displayName": "Field Kit"}}"#,
        ),
        file(
            ".cursor-plugin/plugin.json",
            r#"{"name": "field-kit", "displayName": "Field Kit", "version": "2.4.1",
               "skills": "./skills/", "hooks": "./hooks/hooks-cursor.json"}"#,
        ),
        file(
            "package.json",
            r#"{"name": "field-kit", "version": "2.4.1", "pi": {"skills": ["./skills"]}}"#,
        ),
        file("hooks/hooks.json", r#"{"hooks": {}}"#),
        file("README.md", "# Field Kit\n"),
        file(
            "skills/planning/SKILL.md",
            "---\nname: planning\ndescription: d\n---\n",
        ),
        file(
            "skills/debugging/SKILL.md",
            "---\nname: debugging\ndescription: d\n---\n",
        ),
        file("skills/debugging/reference/notes.md", "Notes."),
        file("tests/codex/test-manifest.sh", "#!/bin/sh\n"),
    ]
}

/// Every form a catalog names its own repository root in is the bundle's plugin folder, never
/// a fetch of another repository.
#[test]
fn a_bundle_catalog_names_its_own_repository_root() -> Result<(), CatalogError> {
    for (format, bytes) in [
        (HarnessId::ClaudeCode, BUNDLE_CLAUDE_CATALOG),
        (HarnessId::Codex, BUNDLE_CODEX_CATALOG),
    ] {
        let catalog = parse_catalog_for(bytes.as_bytes(), "github.com/field/kit", format)?;
        assert_eq!(catalog.name, "field-kit-dev");
        assert_eq!(
            catalog
                .plugins
                .iter()
                .map(|plugin| (plugin.name.as_str(), plugin.source.clone()))
                .collect::<Vec<_>>(),
            [("field-kit", PluginSource::Folder(None))],
            "{format:?}"
        );
    }
    let catalog = parse_catalog(
        br#"{"name": "k", "plugins": [
            {"name": "dot", "source": "."},
            {"name": "local", "source": {"source": "local", "path": "./"}},
            {"name": "local-dot", "source": {"source": "local", "path": "."}},
            {"name": "url-dot", "source": {"source": "url", "url": "."}},
            {"name": "remote", "source": {"source": "url", "url": "https://github.com/a/b"}}]}"#,
        "github.com/field/kit",
    )?;
    for root in ["dot", "local", "local-dot", "url-dot"] {
        assert_eq!(
            catalog
                .plugin(&name(root))
                .map(|entry| entry.source.clone()),
            Some(PluginSource::Folder(None)),
            "{root}"
        );
    }
    assert!(
        matches!(
            catalog.plugin(&name("remote")).map(|entry| &entry.source),
            Some(PluginSource::Repository(_))
        ),
        "another repository is still fetched from there"
    );
    Ok(())
}

/// The bundle's members are its `skills/` folders, read through the first manifest found;
/// its hooks are Not imported, and its manifests and tests are no member.
#[test]
fn a_bundle_plugin_reads_every_skill_under_skills() -> Result<(), CatalogError> {
    let contents = plugin_contents(&bundle_files(), None)?;
    assert_eq!(
        contents.members,
        [
            (Some(path("skills/debugging")), ResourceKind::Skill),
            (Some(path("skills/planning")), ResourceKind::Skill),
        ]
    );
    assert_eq!(contents.not_imported, [NotImported::Hooks]);
    Ok(())
}

/// A plugin-per-folder marketplace: each plugin a folder of the repository, written as `./x`
/// or as a bare name under `metadata.pluginRoot`.
#[test]
fn a_plugin_per_folder_marketplace_reads_each_folder() -> Result<(), CatalogError> {
    let catalog = parse_catalog(
        br#"{"name": "team-plugins", "owner": {"name": "Team"},
             "metadata": {"pluginRoot": "./plugins"},
             "plugins": [{"name": "review-kit", "source": "./plugins/review-kit"},
                         {"name": "deploy", "source": "deploy"}]}"#,
        "github.com/team/plugins",
    )?;
    assert_eq!(
        catalog
            .plugins
            .iter()
            .map(|plugin| (plugin.name.as_str(), plugin.source.clone()))
            .collect::<Vec<_>>(),
        [
            (
                "review-kit",
                PluginSource::Folder(Some(path("plugins/review-kit")))
            ),
            ("deploy", PluginSource::Folder(Some(path("plugins/deploy")))),
        ]
    );
    let contents = plugin_contents(
        &[
            file(".claude-plugin/plugin.json", r#"{"name": "review-kit"}"#),
            file(
                "skills/pr-review/SKILL.md",
                "---\nname: pr-review\ndescription: d\n---\n",
            ),
        ],
        None,
    )?;
    assert_eq!(
        contents.members,
        [(Some(path("skills/pr-review")), ResourceKind::Skill)]
    );
    Ok(())
}

/// A Cursor-only marketplace: Cursor's catalog is read (its format is Cursor's), a bare name is
/// a folder at the repository root, and Cursor's manifest names where the skills are.
#[test]
fn a_cursor_only_marketplace_is_read() -> Result<(), CatalogError> {
    assert_eq!(
        CATALOG_FILES.last(),
        Some(&(".cursor-plugin", "marketplace.json"))
    );
    assert_eq!(catalog_harness(".cursor-plugin"), HarnessId::Cursor);
    assert_eq!(catalog_harness(".claude-plugin"), HarnessId::ClaudeCode);
    assert_eq!(catalog_harness(".agents/plugins"), HarnessId::Codex);
    assert!(HARNESS_PLUGIN_MANIFESTS.contains(&".cursor-plugin/plugin.json"));

    let bytes = br#"{"name": "cursor-team", "owner": {"name": "Team"},
        "plugins": [{"name": "starter", "source": "starter", "description": "Starter"},
                    {"name": "nested", "source": "./more/nested"}]}"#;
    let catalog = parse_catalog_for(bytes, "github.com/team/cursor", HarnessId::Cursor)?;
    let source = |plugin: &str| {
        catalog
            .plugin(&name(plugin))
            .map(|entry| entry.source.clone())
    };
    assert_eq!(
        source("starter"),
        Some(PluginSource::Folder(Some(path("starter"))))
    );
    assert_eq!(
        source("nested"),
        Some(PluginSource::Folder(Some(path("more/nested"))))
    );
    let rooted = parse_catalog_for(
        br#"{"name": "c", "metadata": {"pluginRoot": "plugins"},
             "plugins": [{"name": "starter", "source": "starter"}]}"#,
        "github.com/team/cursor",
        HarnessId::Cursor,
    )?;
    assert_eq!(
        rooted.plugins[0].source,
        PluginSource::Folder(Some(path("plugins/starter")))
    );
    assert!(
        matches!(
            parse_catalog(bytes, "github.com/team/cursor")?
                .plugin(&name("starter"))
                .map(|entry| &entry.source),
            Some(PluginSource::Refused(_))
        ),
        "Claude Code's format still needs ./ or a pluginRoot"
    );

    let contents = plugin_contents(
        &[
            file(
                ".cursor-plugin/plugin.json",
                r#"{"name": "starter", "skills": "./my-skills/"}"#,
            ),
            file(
                "my-skills/greet/SKILL.md",
                "---\nname: greet\ndescription: d\n---\n",
            ),
        ],
        None,
    )?;
    assert_eq!(
        contents.members,
        [(Some(path("my-skills/greet")), ResourceKind::Skill)]
    );
    Ok(())
}

/// Cursor's manifest is read only after Claude Code's and Codex's, and is a component of a
/// plugin that is one root skill, never part of that skill.
#[test]
fn the_cursor_manifest_is_read_after_the_others() -> Result<(), CatalogError> {
    let contents = plugin_contents(
        &[
            file(".claude-plugin/plugin.json", r#"{"name": "k"}"#),
            file(
                ".cursor-plugin/plugin.json",
                r#"{"name": "k", "skills": "./elsewhere/"}"#,
            ),
            file("elsewhere/x/SKILL.md", "x"),
            file("skills/y/SKILL.md", "y"),
        ],
        None,
    )?;
    assert_eq!(
        contents.members,
        [(Some(path("skills/y")), ResourceKind::Skill)],
        "Claude Code's manifest wins, and it names no other folder"
    );
    let root_skill = plugin_contents(
        &[
            file(".cursor-plugin/plugin.json", r#"{"name": "one"}"#),
            file("SKILL.md", "---\nname: one\ndescription: d\n---\n"),
        ],
        None,
    )?;
    assert_eq!(root_skill.members, [(None, ResourceKind::Skill)]);
    assert!(crate::marketplace::plugin::is_component(
        ".cursor-plugin/plugin.json"
    ));
    Ok(())
}
