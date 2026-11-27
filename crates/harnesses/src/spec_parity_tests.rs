//! Golden parity for every built-in harness policy surface.
//!
//! Pins the current spec-driven output: roots, layouts, targets, paths, invocation mappings,
//! supplemental files, discovery, and rendering for every built-in harness × kind × scope.
//!
//! The dump is split into `--- <case-id>` cases. The golden keeps the full text of one
//! representative rendering case per (harness, kind) and a truncated SHA-256 digest for every
//! other case; see [`golden`] for the format and failure output.
//!
//! Regenerate only for an intentional behaviour change:
//! `KITLING_UPDATE_GOLDEN=1 cargo test -p harnesses spec_parity`.

mod golden;

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use domain::{
    harness::HarnessId,
    installation::{HarnessTarget, ResourceInstallRoots},
    library::Project,
    resource::{
        InstructionConfig, InvocationPolicy, InvocationSetting, RepresentationFormat, Resource,
        ResourceFields, ResourceFile, ResourceKind, ResourceOrigin, Scope,
    },
};
use engine::canonical_bundle::{CanonicalBundle, CanonicalBundleFile};

use crate::catalog::render_shared_skill;
use crate::spec::spec;
use crate::{catalog::TargetArtifact, inventory::HarnessEnvironment};

const GOLDEN: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/spec_parity.golden"
);

const KINDS: [ResourceKind; 4] = [
    ResourceKind::Skill,
    ResourceKind::Agent,
    ResourceKind::Command,
    ResourceKind::Instruction,
];

const SCOPES: [Scope; 2] = [Scope::User, Scope::Project];

fn policies() -> Vec<InvocationPolicy> {
    let mut policies = Vec::new();
    for allow_model_invocation in [true, false] {
        for user in [
            InvocationSetting::Inherit,
            InvocationSetting::Allow,
            InvocationSetting::Deny,
        ] {
            policies.push(InvocationPolicy {
                allow_model_invocation,
                user,
            });
        }
    }
    policies
}

struct Redactor(Vec<(String, &'static str)>);

impl Redactor {
    fn new(home: &Path) -> Self {
        let mut prefixes = vec![(home.to_string_lossy().into_owned(), "$HOME")];
        if let Ok(canonical) = home.canonicalize() {
            prefixes.insert(0, (canonical.to_string_lossy().into_owned(), "$HOME"));
        }
        Self(prefixes)
    }

    fn apply(&self, text: &str) -> String {
        let mut text = text.to_owned();
        for (prefix, replacement) in &self.0 {
            text = text.replace(prefix, replacement);
        }
        text
    }
}

fn resource(
    kind: ResourceKind,
    format: RepresentationFormat,
    entrypoint_path: &str,
    content: &str,
    policy: InvocationPolicy,
    instruction: Option<InstructionConfig>,
) -> Resource {
    let fields = ResourceFields {
        invocation_policy: policy,
        instruction,
        id: crate::test_id("resource-1"),
        name: "Code Reviewer".to_owned(),
        slug: crate::test_id("code-reviewer"),
        description: "Reviews: code # carefully".to_owned(),
        kind,
        version: "1".to_owned(),
        author: "Kitling".to_owned(),
        tags: Vec::new(),
        created_at: "2026-01-01T00:00:00Z".to_owned(),
        updated_at: "2026-01-01T00:00:00Z".to_owned(),
        origin: ResourceOrigin::Created,
        format,
        entrypoint_path: entrypoint_path.to_owned(),
        entrypoint_content: content.to_owned(),
        bundle_digest: crate::test_id("digest"),
        files: vec![ResourceFile {
            relative_path: entrypoint_path.to_owned(),
            digest: "digest".to_owned(),
            size: u64::try_from(content.len()).unwrap_or(u64::MAX),
            media_type: "text/markdown".to_owned(),
            executable: false,
        }],
        sources: Vec::new(),
    };
    Resource::try_from_fields(fields)
        .unwrap_or_else(|error| panic!("fixture resource must be valid: {error:?}"))
}

fn bundle(resource: &Resource, extra: &[CanonicalBundleFile]) -> CanonicalBundle {
    let mut files = vec![CanonicalBundleFile {
        relative_path: resource.entrypoint_path.clone(),
        content: resource.entrypoint_content.as_bytes().to_vec(),
        executable: false,
        media_type: "text/markdown".to_owned(),
    }];
    files.extend_from_slice(extra);
    CanonicalBundle::from_verified_files(files)
        .unwrap_or_else(|error| panic!("fixture bundle must be valid: {error}"))
}

/// Resource fixture: (label, kind, format, entrypoint, content, extra bundle files).
type Fixture = (
    &'static str,
    ResourceKind,
    RepresentationFormat,
    &'static str,
    &'static str,
    Vec<CanonicalBundleFile>,
);

/// An existing supplemental YAML file carried in a skill bundle.
fn yaml_extra(path: &str, content: &str) -> CanonicalBundleFile {
    CanonicalBundleFile {
        relative_path: path.to_owned(),
        content: content.as_bytes().to_vec(),
        executable: false,
        media_type: "application/yaml".to_owned(),
    }
}

#[allow(clippy::too_many_lines)]
fn fixtures() -> Vec<Fixture> {
    vec![
        (
            "skill-plain",
            ResourceKind::Skill,
            RepresentationFormat::AgentSkill,
            "SKILL.md",
            "Review the diff.",
            Vec::new(),
        ),
        (
            "skill-frontmatter",
            ResourceKind::Skill,
            RepresentationFormat::AgentSkill,
            "SKILL.md",
            "---\nname: code-reviewer\ndescription: Review\nuser-invocable: false\n---\n\n# Review\n",
            Vec::new(),
        ),
        (
            "skill-partial-frontmatter",
            ResourceKind::Skill,
            RepresentationFormat::AgentSkill,
            "SKILL.md",
            "---\nlicense: MIT\n---\nBody\n",
            vec![yaml_extra(
                "agents/openai.yaml",
                "interface:\n  display_name: Review\npolicy:\n  # keep\n  allow_implicit_invocation: true\n  other: 1\n",
            )],
        ),
        (
            "skill-openai-no-policy",
            ResourceKind::Skill,
            RepresentationFormat::AgentSkill,
            "SKILL.md",
            "Body",
            vec![yaml_extra(
                "agents/openai.yaml",
                "interface:\n  display_name: Review",
            )],
        ),
        (
            "skill-executable-extra",
            ResourceKind::Skill,
            RepresentationFormat::AgentSkill,
            "SKILL.md",
            "# Code Review",
            vec![CanonicalBundleFile {
                relative_path: "scripts/check.sh".to_owned(),
                content: b"#!/bin/sh\n".to_vec(),
                executable: true,
                media_type: "text/plain".to_owned(),
            }],
        ),
        (
            "agent-portable",
            ResourceKind::Agent,
            RepresentationFormat::PortableMarkdown,
            "AGENT.md",
            "  Review agent instructions.  ",
            Vec::new(),
        ),
        (
            "agent-claude",
            ResourceKind::Agent,
            RepresentationFormat::ClaudeAgentMarkdown,
            "AGENT.md",
            "---\nname: code-reviewer\ndescription: Review\ntools: Read\n---\n\nClaude body\n",
            Vec::new(),
        ),
        (
            "agent-cursor",
            ResourceKind::Agent,
            RepresentationFormat::CursorAgentMarkdown,
            "AGENT.md",
            "---\nname: code-reviewer\nmodel: fast\n---\nCursor body",
            Vec::new(),
        ),
        (
            "agent-opencode",
            ResourceKind::Agent,
            RepresentationFormat::OpenCodeAgentMarkdown,
            "AGENT.md",
            "---\ndescription: Review\nmode: subagent\n---\n\nOpenCode body\n",
            Vec::new(),
        ),
        (
            "agent-codex",
            ResourceKind::Agent,
            RepresentationFormat::CodexAgentToml,
            "agent.toml",
            "name = \"code_reviewer\"\ndescription = \"Review\"\ndeveloper_instructions = \"Codex \\\"body\\\"\\u007F\"\n",
            Vec::new(),
        ),
        (
            "agent-codex-invalid",
            ResourceKind::Agent,
            RepresentationFormat::CodexAgentToml,
            "agent.toml",
            "not toml = = \n",
            Vec::new(),
        ),
        (
            "command-portable",
            ResourceKind::Command,
            RepresentationFormat::PortableMarkdown,
            "COMMAND.md",
            "Run the review.\n",
            Vec::new(),
        ),
        (
            "command-claude",
            ResourceKind::Command,
            RepresentationFormat::ClaudeCommandMarkdown,
            "COMMAND.md",
            "---\ndescription: Review\n---\n\nClaude command\n",
            Vec::new(),
        ),
        (
            "command-opencode",
            ResourceKind::Command,
            RepresentationFormat::OpenCodeCommandMarkdown,
            "COMMAND.md",
            "---\ndescription: Review\nautoinvoke: true\n---\nOpenCode command",
            Vec::new(),
        ),
        (
            "command-frontmatter",
            ResourceKind::Command,
            RepresentationFormat::PortableMarkdown,
            "COMMAND.md",
            "---\nname: code-reviewer\ndescription: Review\n---\nBody",
            Vec::new(),
        ),
        (
            "instruction",
            ResourceKind::Instruction,
            RepresentationFormat::KitlingMarkdown,
            "AGENTS.md",
            "# Instructions\n",
            Vec::new(),
        ),
    ]
}

fn instruction_configs() -> Vec<Option<InstructionConfig>> {
    let config = |path: &str| InstructionConfig {
        harness: None,
        placement: domain::resource::InstructionPlacement::ProjectRoot,
        relative_path: Some(path.to_owned()),
    };
    vec![
        None,
        Some(config("docs/CUSTOM.md")),
        Some(config("../escape.md")),
        Some(config("/absolute.md")),
        Some(config("")),
    ]
}

/// Short, stable case-id segment for an invocation policy, for example `m1-inherit`.
fn policy_id(policy: InvocationPolicy) -> String {
    let user = match policy.user {
        InvocationSetting::Inherit => "inherit",
        InvocationSetting::Allow => "allow",
        InvocationSetting::Deny => "deny",
    };
    format!("m{}-{user}", u8::from(policy.allow_model_invocation))
}

/// Case-id segment for an optional instruction path: `-` when absent, otherwise quoted.
fn config_id(config: Option<&InstructionConfig>) -> String {
    config
        .and_then(|config| config.relative_path.as_ref())
        .map_or_else(|| "-".to_owned(), |path| format!("{path:?}"))
}

fn write_artifact(output: &mut String, redactor: &Redactor, artifact: &TargetArtifact) {
    let _ = writeln!(
        output,
        "    root={} path={} primary={} directory={} compatibility={:?}",
        redactor.apply(&artifact.root_path),
        artifact.artifact_relative_path,
        artifact.primary_relative_path,
        artifact.directory,
        artifact.compatibility
    );
    let _ = writeln!(output, "    note={}", artifact.note);
    for file in &artifact.files {
        let _ = writeln!(
            output,
            "    file {} -> {} exec={} media={}\n{}",
            file.relative_path,
            file.target_relative_path,
            file.executable,
            file.media_type,
            indent(&String::from_utf8_lossy(&file.content))
        );
    }
}

fn indent(text: &str) -> String {
    text.split('\n')
        .map(|line| format!("      |{line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn paths(redactor: &Redactor, paths: &[PathBuf]) -> String {
    redactor.apply(&format!("{paths:?}"))
}

#[allow(clippy::too_many_lines)]
fn build_home(home: &Path, populated: bool) -> PathBuf {
    let project = home.join("project");
    fs::create_dir_all(&project).unwrap_or_else(|error| panic!("project: {error}"));
    if populated {
        for directory in [
            ".claude/skills/claude-skill",
            ".claude/agents",
            ".claude/commands",
            ".codex/skills/codex-skill",
            ".codex/agents",
            ".codex/prompts",
            ".cursor/skills/cursor-skill",
            ".cursor/agents",
            ".cursor/commands",
            ".config/opencode/skills/opencode-skill",
            ".config/opencode/agents",
            ".config/opencode/commands",
            ".dsh/skills/dsh-skill",
            ".dsh/skills/.system/hidden",
            ".agents/skills/shared-skill/agents",
            "project/.claude/skills/p-claude",
            "project/.codex/agents",
            "project/.codex/prompts",
            "project/.agents/skills/p-shared",
            "project/.cursor/skills/p-cursor",
            "project/.opencode/commands",
            "project/.dsh/skills/p-dsh",
            ".pi/agent/skills/group/pi-skill",
            ".pi/agent/prompts",
            "project/.pi/skills",
            "project/.pi/prompts",
        ] {
            fs::create_dir_all(home.join(directory))
                .unwrap_or_else(|error| panic!("fixture dir: {error}"));
        }
        let skill =
            |name: &str| format!("---\nname: {name}\ndescription: {name} skill\n---\n\nBody\n");
        for (path, content) in [
            (".claude/skills/claude-skill/SKILL.md", skill("claude-skill")),
            (".codex/skills/codex-skill/SKILL.md", skill("codex-skill")),
            (".cursor/skills/cursor-skill/SKILL.md", skill("cursor-skill")),
            (
                ".config/opencode/skills/opencode-skill/SKILL.md",
                skill("opencode-skill"),
            ),
            (".dsh/skills/dsh-skill/SKILL.md", skill("dsh-skill")),
            (".dsh/skills/.system/hidden/SKILL.md", skill("hidden")),
            (".agents/skills/shared-skill/SKILL.md", skill("shared-skill")),
            (
                ".agents/skills/shared-skill/agents/openai.yaml",
                "policy:\n  allow_implicit_invocation: false\n".to_owned(),
            ),
            (
                ".claude/agents/claude-agent.md",
                "---\nname: claude-agent\ndescription: Agent\n---\nBody\n".to_owned(),
            ),
            (
                ".claude/commands/claude-command.md",
                "---\ndescription: Command\n---\nBody\n".to_owned(),
            ),
            (
                ".codex/agents/codex-agent.toml",
                "name = \"codex_agent\"\ndescription = \"Agent\"\ndeveloper_instructions = \"Body\"\n"
                    .to_owned(),
            ),
            (".codex/prompts/codex-prompt.md", "Prompt body\n".to_owned()),
            (
                ".cursor/agents/cursor-agent.md",
                "---\nname: cursor-agent\ndescription: Agent\n---\nBody\n".to_owned(),
            ),
            (".cursor/commands/cursor-command.md", "Command\n".to_owned()),
            (
                ".config/opencode/agents/opencode-agent.md",
                "---\ndescription: Agent\n---\nBody\n".to_owned(),
            ),
            (
                ".config/opencode/commands/opencode-command.md",
                "---\ndescription: Command\n---\nBody\n".to_owned(),
            ),
            (".claude/CLAUDE.md", "# Claude\n".to_owned()),
            (".codex/AGENTS.md", "# Codex\n".to_owned()),
            (".dsh/AGENTS.md", "# DeepSeek\n".to_owned()),
            (".pi/agent/skills/group/pi-skill/SKILL.md", skill("pi-skill")),
            (".pi/agent/skills/pi-loose.md", skill("pi-loose")),
            (
                ".pi/agent/prompts/pi-prompt.md",
                "---\ndescription: Prompt\n---\nReview $ARGUMENTS\n".to_owned(),
            ),
            (".pi/agent/AGENTS.md", "# Pi\n".to_owned()),
            ("project/.pi/skills/p-pi.md", skill("p-pi")),
            (
                "project/.pi/prompts/p-pi-prompt.md",
                "---\ndescription: Prompt\n---\nShip $1\n".to_owned(),
            ),
            (
                "project/.claude/skills/p-claude/SKILL.md",
                skill("p-claude"),
            ),
            (
                "project/.agents/skills/p-shared/SKILL.md",
                skill("p-shared"),
            ),
            (
                "project/.cursor/skills/p-cursor/SKILL.md",
                skill("p-cursor"),
            ),
            ("project/.dsh/skills/p-dsh/SKILL.md", skill("p-dsh")),
            (
                "project/.codex/agents/p-agent.toml",
                "name = \"p_agent\"\ndescription = \"Agent\"\ndeveloper_instructions = \"Body\"\n"
                    .to_owned(),
            ),
            ("project/.codex/prompts/p-prompt.md", "Prompt\n".to_owned()),
            (
                "project/.opencode/commands/p-command.md",
                "---\ndescription: Command\n---\nBody\n".to_owned(),
            ),
            ("project/AGENTS.md", "# Project agents\n".to_owned()),
            ("project/CLAUDE.md", "# Project claude\n".to_owned()),
            ("project/AGENTS.local.md", "# Local\n".to_owned()),
        ] {
            fs::write(home.join(path), content)
                .unwrap_or_else(|error| panic!("fixture file: {error}"));
        }
    }
    project
}

/// Environment with every supported per-harness override applied.
fn override_environment(home: &Path) -> HarnessEnvironment {
    for directory in [
        "claude-alt",
        "codex-alt",
        "oc-custom",
        "dsh-alt",
        "shared-alt",
        "pi-alt",
    ] {
        fs::create_dir_all(home.join(directory))
            .unwrap_or_else(|error| panic!("override dir: {error}"));
    }
    let mut environment = HarnessEnvironment::for_home(home);
    environment.set_root_for_test(HarnessId::ClaudeCode, "config", home.join("claude-alt"));
    environment.set_root_for_test(HarnessId::Codex, "config", home.join("codex-alt"));
    environment.set_root_for_test(HarnessId::OpenCode, "config", home.join("oc-custom"));
    environment.set_root_for_test(HarnessId::DeepSeek, "config", home.join("dsh-alt"));
    environment.set_root_for_test(HarnessId::Pi, "config", home.join("pi-alt"));
    environment.set_root_for_test(
        HarnessId::DeepSeek,
        "shared_agents",
        home.join("shared-alt"),
    );
    environment
}

fn project(path: &Path) -> Project {
    Project {
        id: "project-1".to_owned(),
        name: "Project".to_owned(),
        path: path.to_string_lossy().into_owned(),
        resource_ids: Vec::new(),
    }
}

#[allow(clippy::too_many_lines)]
fn dump_environment(
    output: &mut String,
    label: &str,
    home: &Path,
    environment: &HarnessEnvironment,
    project_root: &Path,
) {
    let redactor = Redactor::new(home);
    let projects = [project(project_root)];
    let _ = writeln!(output, "--- env-{label}");
    let mut snapshot = domain::library::LibrarySnapshot {
        projects: projects.to_vec(),
        ..domain::library::LibrarySnapshot::default()
    };
    crate::inventory::apply_harness_inventory(&mut snapshot, environment);
    for target in &snapshot.targets {
        let _ = writeln!(output, "target {}", redactor.apply(&format!("{target:?}")));
    }
    for summary in &snapshot.harnesses {
        let _ = writeln!(output, "summary {summary:?}");
    }
    for harness in HarnessId::BUILT_IN {
        let adapter = spec(harness);
        let _ = writeln!(output, "--- env-{label}/{}", adapter.wire_id());
        let _ = writeln!(
            output,
            "configuration_root {}",
            redactor.apply(&format!("{:?}", adapter.configuration_root(environment)))
        );
        let discovery = adapter.user_discovery_roots(environment);
        let watch = adapter.user_watch_roots(environment);
        let _ = writeln!(output, "discovery {}", paths(&redactor, &discovery));
        let _ = writeln!(output, "watch {}", paths(&redactor, &watch));
        let _ = writeln!(
            output,
            "user_target {}",
            redactor.apply(&format!("{:?}", adapter.user_target(environment)))
        );
        let _ = writeln!(
            output,
            "user_targets {}",
            redactor.apply(&format!("{:?}", adapter.user_targets(environment)))
        );
        let _ = writeln!(
            output,
            "user_configuration_exists {}",
            adapter.user_configuration_exists(environment)
        );
        let mut layout_roots = discovery.clone();
        layout_roots.extend(watch.iter().cloned());
        layout_roots.push(home.join("unrelated"));
        layout_roots.push(home.join("somewhere/.agents"));
        for root in layout_roots {
            let _ = writeln!(
                output,
                "user_layout {} => {}",
                redactor.apply(&root.to_string_lossy()),
                redactor.apply(&format!("{:?}", adapter.user_layout(environment, &root)))
            );
        }
        let _ = writeln!(
            output,
            "project_layouts {}",
            redactor.apply(&format!("{:?}", adapter.project_layouts(project_root)))
        );
        let _ = writeln!(
            output,
            "project_configuration_exists {}",
            adapter.project_configuration_exists(project_root)
        );
        let _ = writeln!(
            output,
            "project_install_roots {}",
            redactor.apply(&format!(
                "{:?}",
                adapter.project_install_roots(project_root)
            ))
        );
        let _ = writeln!(
            output,
            "project_source_removal_roots {}",
            paths(
                &redactor,
                &adapter.project_source_removal_roots(project_root)
            )
        );
        for target in snapshot
            .targets
            .iter()
            .filter(|target| target.harness == harness)
        {
            for kind in KINDS {
                let _ = writeln!(
                    output,
                    "target_discovery_roots {} {kind:?} {}",
                    target.id,
                    paths(
                        &redactor,
                        &adapter.target_discovery_roots(environment, target, kind)
                    )
                );
            }
        }
        let _ = writeln!(
            output,
            "watch_roots {}",
            paths(
                &redactor,
                &crate::discovery::discovery_watch_roots_for_harnesses(
                    environment,
                    &projects,
                    [harness]
                )
            )
        );
    }
    let _ = writeln!(output, "--- env-{label}/candidates");
    match crate::discovery::discover_native_resources(environment, &projects) {
        Ok(scan) => {
            let mut lines = scan
                .candidates
                .iter()
                .flat_map(|candidate| {
                    candidate.item.locations.iter().map(|location| {
                        redactor.apply(&format!(
                            "candidate {:?} {:?} slug={} name={} desc={} status={:?} policy={:?} logical={} relative={:?} format={:?} diagnostics={:?}",
                            location.harness,
                            location.scope,
                            candidate.item.slug,
                            candidate.item.name,
                            candidate.item.description,
                            candidate.item.status,
                            candidate.invocation_policy,
                            location.logical_path,
                            location.relative_path,
                            location.format,
                            candidate.item.diagnostics,
                        ))
                    })
                })
                .collect::<Vec<_>>();
            lines.sort();
            for line in lines {
                let _ = writeln!(output, "{line}");
            }
        }
        Err(error) => {
            let _ = writeln!(output, "discovery error {error}");
        }
    }
}

#[allow(clippy::too_many_lines)]
fn dump_static(output: &mut String) {
    for harness in HarnessId::BUILT_IN {
        let adapter = spec(harness);
        let _ = writeln!(output, "--- static/{}", adapter.wire_id());
        let _ = writeln!(
            output,
            "runtime_descriptors {:?}",
            crate::spec::runtime_probe_specs(harness)
        );
        for kind in KINDS {
            let _ = writeln!(output, "supports {kind:?} {}", adapter.supports_kind(kind));
        }
        for scope in SCOPES {
            let _ = writeln!(
                output,
                "paths {scope:?} skill={} agent={} command={:?}",
                adapter.skill_path(scope, "code-reviewer"),
                adapter.agent_path(scope, "code-reviewer"),
                adapter.command_path(scope, "code-reviewer"),
            );
            for config in instruction_configs() {
                let _ = writeln!(
                    output,
                    "instruction_path {scope:?} {:?} => {}",
                    config
                        .as_ref()
                        .and_then(|config| config.relative_path.clone()),
                    adapter.instruction_path(scope, "code-reviewer", config.as_ref())
                );
            }
            let _ = writeln!(
                output,
                "command_note {scope:?} {}",
                adapter.command_note(scope)
            );
        }
        let _ = writeln!(
            output,
            "instruction_user_override {:?}",
            adapter.instruction_user_override()
        );
        for exact in [true, false] {
            let _ = writeln!(
                output,
                "agent_compatibility {exact} {:?} {}",
                adapter.agent_compatibility(exact),
                adapter.agent_note(exact)
            );
        }
        let _ = writeln!(
            output,
            "command_compatibility {:?}",
            adapter.command_compatibility()
        );
        for policy in policies() {
            let _ = writeln!(
                output,
                "invocation {policy:?} fields={:?} command_defaults={:?}",
                adapter.invocation_policy_fields(policy),
                adapter.command_skill_default_fields(policy)
            );
        }
    }
}

#[allow(clippy::too_many_lines)]
fn dump_rendering(output: &mut String) {
    let redactor = Redactor(Vec::new());
    for (label, kind, format, entrypoint, content, extra) in fixtures() {
        let kind_policies = if kind == ResourceKind::Instruction {
            vec![InvocationPolicy::default()]
        } else {
            policies()
        };
        for policy in kind_policies {
            let configs = if kind == ResourceKind::Instruction {
                instruction_configs()
            } else {
                vec![None]
            };
            for config in configs {
                let resource = resource(kind, format, entrypoint, content, policy, config.clone());
                let bundle = bundle(&resource, &extra);
                for harness in HarnessId::BUILT_IN {
                    let adapter = spec(harness);
                    let _ = writeln!(
                        output,
                        "--- {label}/{}{}/{}",
                        policy_id(policy),
                        if kind == ResourceKind::Instruction {
                            format!("/{}", config_id(config.as_ref()))
                        } else {
                            String::new()
                        },
                        adapter.wire_id()
                    );
                    if kind == ResourceKind::Agent {
                        let _ = writeln!(
                            output,
                            "  agent_document {:?}",
                            adapter.agent_document(&resource)
                        );
                    }
                    if kind == ResourceKind::Command {
                        let _ = writeln!(
                            output,
                            "  command_document {:?}",
                            adapter.command_document(&resource)
                        );
                    }
                    if kind == ResourceKind::Skill {
                        let supplemental = adapter.supplemental_skill_files(&resource);
                        for file in &supplemental {
                            let _ = writeln!(
                                output,
                                "  supplemental {} media={} create={}\n{}",
                                file.relative_path,
                                file.media_type,
                                file.create_if_missing,
                                indent(&String::from_utf8_lossy(&file.content))
                            );
                            for existing in extra.iter().filter(|extra| !extra.executable) {
                                let merged = adapter.merge_supplemental_skill_file(
                                    &resource,
                                    file.relative_path,
                                    &existing.content,
                                    file.content.clone(),
                                );
                                let _ = writeln!(
                                    output,
                                    "  merged\n{}",
                                    indent(&String::from_utf8_lossy(&merged))
                                );
                            }
                        }
                    }
                    for scope in SCOPES {
                        let target = HarnessTarget {
                            id: crate::test_id(format!("{}:{scope:?}", adapter.wire_id())),
                            harness,
                            scope,
                            label: "Target".to_owned(),
                            root_path: "/root".to_owned(),
                            install_roots: ResourceInstallRoots {
                                skill: Some("/skills-root".to_owned()),
                                agent: Some("/agents-root".to_owned()),
                                command: None,
                                instruction: Some("/instructions-root".to_owned()),
                            },
                            project_id: None,
                            available: true,
                        };
                        let _ = writeln!(output, "  render {scope:?}");
                        match crate::catalog::render(&resource, &bundle, &target) {
                            Ok(artifact) => write_artifact(output, &redactor, &artifact),
                            Err(error) => {
                                let _ = writeln!(output, "    error {error}");
                            }
                        }
                    }
                }
                if kind == ResourceKind::Skill {
                    for pair in [
                        [HarnessId::Codex, HarnessId::ClaudeCode],
                        [HarnessId::ClaudeCode, HarnessId::Codex],
                        [HarnessId::ClaudeCode, HarnessId::Cursor],
                        [HarnessId::Codex, HarnessId::OpenCode],
                        [HarnessId::DeepSeek, HarnessId::ClaudeCode],
                    ] {
                        let target = HarnessTarget {
                            id: crate::test_id("shared"),
                            harness: pair[0],
                            scope: Scope::User,
                            label: "Shared".to_owned(),
                            root_path: "/root".to_owned(),
                            install_roots: ResourceInstallRoots::default(),
                            project_id: None,
                            available: true,
                        };
                        let _ = writeln!(
                            output,
                            "--- shared/{label}/{}/{}+{}",
                            policy_id(policy),
                            spec(pair[0]).wire_id(),
                            spec(pair[1]).wire_id()
                        );
                        match render_shared_skill(&resource, &bundle, &target, &pair, "/shared") {
                            Ok(artifact) => write_artifact(output, &redactor, &artifact),
                            Err(error) => {
                                let _ = writeln!(output, "    error {error}");
                            }
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn spec_parity_every_builtin_harness_matches_the_golden_policy_dump() {
    let mut output = String::new();
    dump_static(&mut output);
    for (label, populated, overrides) in [
        ("empty", false, false),
        ("populated", true, false),
        ("overrides", true, true),
    ] {
        let home = tempfile::tempdir().unwrap_or_else(|error| panic!("home: {error}"));
        let project_root = build_home(home.path(), populated);
        let environment = if overrides {
            override_environment(home.path())
        } else {
            HarnessEnvironment::for_home(home.path())
        };
        dump_environment(&mut output, label, home.path(), &environment, &project_root);
    }
    dump_rendering(&mut output);

    golden::check(GOLDEN, &output);
}
