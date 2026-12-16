use std::fs;
use std::path::PathBuf;

use domain::{
    harness::HarnessId,
    resource::{ResourceKind, Scope},
};

use super::*;
use crate::test_fixtures::TestResult;
use registry::HarnessRegistry;

const SUPPORTED_HARNESSES: [HarnessId; 13] = HarnessId::BUILT_IN;

fn builtin_specs() -> Vec<&'static HarnessSpec> {
    HarnessRegistry::built_in().specs().collect()
}

const MINIMAL: &str = r#"
id = "example"
name = "Example"
kinds = ["skill", "instruction"]

[roots.config]
env = "EXAMPLE_HOME"
default = ["~/.example"]

[user]
discover = [{ root = "config" }]
watch = [{ root = "config" }]
default_layout = "native"

[[user.targets]]
identity = "user"
root = "config"

[project]
config_dirs = [".example"]
removal_roots = [".example"]
layouts = [{ layout = "native", prefix = ".example" }]

[layouts.native]
skills = "skills"
instruction_roots = ["."]
instruction_files = ["AGENTS.md"]

[skill]
paths = { user = "skills/{slug}", project = ".example/skills/{slug}" }

[instruction]
paths = { user = "AGENTS.md", project = "AGENTS.md" }

[invocation.model]
key = "disable-model-invocation"
denied = "true"
"#;

fn invalid(text: &str) -> String {
    match HarnessSpec::from_toml(text, "test") {
        Ok(spec) => panic!("spec {} should be rejected", spec.id),
        Err(error) => error.to_string(),
    }
}

fn write(path: &Path, text: &str) {
    fs::write(path, text).unwrap_or_else(|error| panic!("write {}: {error}", path.display()));
}

fn directory() -> tempfile::TempDir {
    tempfile::tempdir().unwrap_or_else(|error| panic!("temporary directory: {error}"))
}

#[test]
fn module_doc_example_is_a_valid_spec() {
    let spec = HarnessSpec::from_toml(MINIMAL, "example")
        .unwrap_or_else(|error| panic!("example spec: {error}"));
    assert_eq!(spec.id, "example");
    assert!(spec.supports_kind(ResourceKind::Skill));
    assert!(!spec.supports_kind(ResourceKind::Agent));
}

#[test]
fn builtin_specs_back_every_supported_harness_in_order() {
    let specs = builtin_specs();
    assert_eq!(specs.len(), SUPPORTED_HARNESSES.len());
    for (spec, harness) in specs.iter().zip(SUPPORTED_HARNESSES) {
        assert_eq!(spec.id, harness.wire_value());
        assert_eq!(display_name(harness), spec.name);
        assert!(
            install_url(harness).is_some_and(|url| url.starts_with("https://")),
            "{} links to its install page",
            spec.name
        );
        assert_eq!(super::spec(harness), *spec);
        assert_eq!(HarnessRegistry::built_in().spec(harness), Some(*spec));
        assert_eq!(spec.skills_only, harness.is_skills_only(), "{}", spec.name);
    }
}

#[test]
fn harnesses_with_usage_evidence_declare_registered_parsers() {
    let mut declaring = builtin_specs()
        .into_iter()
        .filter(|spec| !spec.usage.is_empty())
        .map(|spec| spec.id.as_str())
        .collect::<Vec<_>>();
    declaring.sort_unstable();
    assert_eq!(
        declaring,
        vec![
            "antigravity",
            "claude-code",
            "codex",
            "cursor",
            "omp",
            "opencode",
            "pi"
        ]
    );
    for (harness, source_id, path) in [
        (
            HarnessId::Codex,
            crate::usage::CODEX_USAGE_SOURCE_ID,
            "sessions",
        ),
        (
            HarnessId::ClaudeCode,
            crate::usage::CLAUDE_CODE_USAGE_SOURCE_ID,
            "projects",
        ),
        (
            HarnessId::Cursor,
            crate::usage::CURSOR_USAGE_SOURCE_ID,
            "projects",
        ),
        (HarnessId::Pi, crate::usage::PI_USAGE_SOURCE_ID, "sessions"),
        (HarnessId::Omp, crate::usage::PI_USAGE_SOURCE_ID, "sessions"),
    ] {
        let source = &super::spec(harness).usage[0];
        assert_eq!(source.source_id, source_id);
        assert_eq!(
            (source.root.as_str(), source.path.as_str()),
            ("config", path)
        );
        assert!(source.parser.transcripts().is_some(), "{harness}");
    }
    let opencode = &super::spec(HarnessId::OpenCode).usage[0];
    assert_eq!(opencode.source_id, crate::usage::OPENCODE_USAGE_SOURCE_ID);
    assert_eq!(
        (opencode.root.as_str(), opencode.path.as_str()),
        ("data", "opencode")
    );
    assert_eq!(opencode.parser, crate::usage::UsageParser::OpenCodeDatabase);
    let antigravity = &super::spec(HarnessId::Antigravity).usage;
    assert_eq!(antigravity.len(), 2);
    assert_eq!(
        antigravity[0].source_id,
        crate::usage::ANTIGRAVITY_CLI_USAGE_SOURCE_ID
    );
    assert_eq!(
        (antigravity[0].root.as_str(), antigravity[0].path.as_str()),
        ("gemini_home", "antigravity-cli")
    );
    assert_eq!(
        antigravity[0].parser,
        crate::usage::UsageParser::AntigravityDatabase
    );
    assert_eq!(
        antigravity[1].source_id,
        crate::usage::ANTIGRAVITY_APP_USAGE_SOURCE_ID
    );
    assert_eq!(
        (antigravity[1].root.as_str(), antigravity[1].path.as_str()),
        ("gemini_home", "antigravity")
    );
    assert_eq!(
        antigravity[1].parser,
        crate::usage::UsageParser::AntigravityDatabase
    );
}

#[test]
fn validation_rejects_bad_usage_sources() {
    let usage = |source_id: &str, root: &str, path: &str, parser: &str| {
        format!(
            "{MINIMAL}\n[[usage]]\nsource_id = \"{source_id}\"\nroot = \"{root}\"\n\
             path = \"{path}\"\nparser = \"{parser}\"\n"
        )
    };
    let valid = usage("logs-v1", "config", "logs", "codex-rollout-jsonl");
    assert!(HarnessSpec::from_toml(&valid, "test").is_ok());
    for (text, expected) in [
        (
            usage("logs-v1", "config", "logs", "nope"),
            "unknown usage parser",
        ),
        (
            usage("logs-v1", "missing", "logs", "codex-rollout-jsonl"),
            "unknown root",
        ),
        (
            usage("logs-v1", "config", "../logs", "codex-rollout-jsonl"),
            "..",
        ),
        (
            usage("", "config", "logs", "codex-rollout-jsonl"),
            "usage source id",
        ),
        (
            format!(
                "{valid}\n[[usage]]\nsource_id = \"logs-v1\"\nroot = \"config\"\n\
                 path = \"other\"\nparser = \"codex-rollout-jsonl\"\n"
            ),
            "usage source id",
        ),
        (
            format!("{valid}listing_budget_chars = 0\n"),
            "listing_budget_chars",
        ),
    ] {
        let error = invalid(&text);
        assert!(error.contains(expected), "{expected}: {error}");
    }
}

#[test]
fn usage_listing_budget_is_optional_and_unset_in_builtin_specs() {
    let without = format!(
        "{MINIMAL}\n[[usage]]\nsource_id = \"logs-v1\"\nroot = \"config\"\n\
         path = \"logs\"\nparser = \"codex-rollout-jsonl\"\n"
    );
    let spec = HarnessSpec::from_toml(&without, "test")
        .unwrap_or_else(|error| panic!("a spec without a listing budget validates: {error}"));
    assert_eq!(spec.usage[0].listing_budget_chars, None);
    let with = format!("{without}listing_budget_chars = 15000\n");
    let spec = HarnessSpec::from_toml(&with, "test")
        .unwrap_or_else(|error| panic!("a positive listing budget validates: {error}"));
    assert_eq!(spec.usage[0].listing_budget_chars, Some(15_000));
    // No built-in budget is verified yet.
    assert!(
        builtin_specs()
            .iter()
            .flat_map(|spec| &spec.usage)
            .all(|source| source.listing_budget_chars.is_none())
    );
}

#[test]
fn linked_delivery_pairs_derived_from_specs_match_the_codex_claude_pairing() {
    let mut pairs = Vec::new();
    for owner in SUPPORTED_HARNESSES {
        for alias in SUPPORTED_HARNESSES {
            for kind in [
                ResourceKind::Skill,
                ResourceKind::Agent,
                ResourceKind::Command,
                ResourceKind::Instruction,
            ] {
                if linked_delivery_eligible(owner, alias, kind) {
                    pairs.push((owner, alias, kind));
                }
            }
        }
    }
    assert_eq!(
        pairs,
        vec![
            (HarnessId::Codex, HarnessId::ClaudeCode, ResourceKind::Skill),
            (
                HarnessId::Codex,
                HarnessId::ClaudeCode,
                ResourceKind::Instruction
            ),
        ]
    );
}

#[test]
fn validation_rejects_an_unsafe_instruction_override() {
    let error = invalid(&MINIMAL.replace(
        "[instruction]\n",
        "[instruction]\nuser_override = \"../AGENTS.override.md\"\n",
    ));
    assert!(error.contains(".."), "{error}");
}

#[test]
fn validation_rejects_path_traversal() {
    for text in [
        MINIMAL.replace("user = \"skills/{slug}\"", "user = \"../skills/{slug}\""),
        MINIMAL.replace(
            "removal_roots = [\".example\"]",
            "removal_roots = [\"a/../../b\"]",
        ),
        MINIMAL.replace("default = [\"~/.example\"]", "default = [\"~/../etc\"]"),
        MINIMAL.replace("prefix = \".example\"", "prefix = \"..\""),
    ] {
        let error = invalid(&text);
        assert!(error.contains(".."), "{error}");
    }
}

#[test]
fn validation_rejects_absolute_paths() {
    let error = invalid(&MINIMAL.replace(
        "paths = { user = \"AGENTS.md\"",
        "paths = { user = \"/etc/AGENTS.md\"",
    ));
    assert!(error.contains("absolute"), "{error}");
    let error = invalid(&MINIMAL.replace("skills = \"skills\"", "skills = \"/skills\""));
    assert!(error.contains("unsafe path"), "{error}");
    let error =
        invalid(&MINIMAL.replace("default = [\"~/.example\"]", "default = [\"/opt/example\"]"));
    assert!(error.contains("must start with"), "{error}");
}

/// An install link opens in the browser, so it must be a plain https address.
#[test]
fn validation_rejects_an_install_url_that_is_not_https() {
    for url in [
        "http://example.com",
        "file:///Applications",
        "https://",
        "https://a b",
    ] {
        let error = invalid(&MINIMAL.replace(
            "name = \"Example\"\n",
            &format!("name = \"Example\"\ninstall_url = \"{url}\"\n"),
        ));
        assert!(error.contains("install_url"), "{url}: {error}");
    }
}

#[test]
fn validation_rejects_unknown_codecs() {
    let error = invalid(&MINIMAL.replace("[skill]\n", "[skill]\ncodec = \"yaml-anything\"\n"));
    assert!(error.contains("unknown codec yaml-anything"), "{error}");
}

#[test]
fn validation_rejects_unknown_placeholders_references_and_fields() {
    for (text, expected) in [
        (
            MINIMAL.replace("{slug}\", project", "{nope}\", project"),
            "unknown placeholder",
        ),
        (
            MINIMAL.replace(
                "default_layout = \"native\"",
                "default_layout = \"missing\"",
            ),
            "unknown layout",
        ),
        (
            MINIMAL.replace(
                "watch = [{ root = \"config\" }]",
                "watch = [{ root = \"elsewhere\" }]",
            ),
            "unknown root",
        ),
        (
            MINIMAL.replace(
                "kinds = [\"skill\", \"instruction\"]",
                "kinds = [\"skill\"]",
            ),
            "Instruction",
        ),
        (format!("{MINIMAL}\nsurprise = true\n"), "parse"),
    ] {
        let error = invalid(&text);
        assert!(error.contains(expected), "{expected}: {error}");
    }
}

#[test]
fn load_user_specs_keeps_valid_files_and_reports_each_rejected_one() {
    let custom = MINIMAL.replace("id = \"example\"", "id = \"custom:example\"");
    let specs_dir = directory();
    write(&specs_dir.path().join("a.toml"), &custom);
    write(&specs_dir.path().join("notes.txt"), "not a spec");
    let loaded = load_user_specs(specs_dir.path());
    assert_eq!(loaded.specs.len(), 1);
    assert!(loaded.rejected.is_empty());

    write(&specs_dir.path().join("b.toml"), &custom);
    write(&specs_dir.path().join("c.toml"), MINIMAL);
    write(
        &specs_dir.path().join("d.toml"),
        &MINIMAL.replace("id = \"example\"", "id = \"codex\""),
    );
    write(
        &specs_dir.path().join("e.toml"),
        &custom.replace("config_dirs = [\".example\"]", "config_dirs = [\"/\"]"),
    );
    write(&specs_dir.path().join("f.toml"), "id = [");
    let loaded = load_user_specs(specs_dir.path());
    assert_eq!(
        loaded
            .specs
            .iter()
            .map(|spec| spec.id.as_str())
            .collect::<Vec<_>>(),
        ["custom:example"]
    );
    assert!(matches!(
        loaded.rejected.as_slice(),
        [
            SpecError::DuplicateId(duplicate),
            SpecError::Invalid { id: outside, .. },
            SpecError::Invalid { id: shadow, .. },
            SpecError::Invalid { .. },
            SpecError::Parse { .. },
        ] if duplicate == "custom:example" && outside == "example" && shadow == "codex"
    ));

    assert!(
        load_user_specs(&specs_dir.path().join("missing"))
            .rejected
            .is_empty()
    );
}

#[test]
fn root_resolution_prefers_env_then_first_resolvable_candidate() {
    let spec = RootSpec {
        env: Some("OVERRIDE".to_owned()),
        default: vec!["$XDG/app".to_owned(), "~/.app".to_owned()],
        managed: Vec::new(),
    };
    let home = Path::new("/home/me");
    let none = |_: &str| None;
    let xdg = |name: &str| (name == "XDG").then(|| PathBuf::from("/xdg"));
    let both = |name: &str| match name {
        "XDG" => Some(PathBuf::from("/xdg")),
        "OVERRIDE" => Some(PathBuf::from("/override")),
        _ => None,
    };
    let path = |resolved: Option<resolve::ResolvedRoot>| resolved.map(|root| root.path);
    assert_eq!(
        path(resolve::resolve_root(&spec, Some(home), None)),
        Some(home.join(".app"))
    );
    assert_eq!(
        path(resolve::resolve_root(&spec, Some(home), Some(&none))),
        Some(home.join(".app"))
    );
    assert_eq!(
        path(resolve::resolve_root(&spec, Some(home), Some(&xdg))),
        Some(PathBuf::from("/xdg/app"))
    );
    assert_eq!(
        path(resolve::resolve_root(&spec, None, Some(&both))),
        Some(PathBuf::from("/override"))
    );
    assert_eq!(resolve::resolve_root(&spec, None, Some(&none)), None);
}

#[test]
fn resolve_root_reports_the_variable_it_used() {
    let spec = RootSpec {
        env: Some("CODEX_HOME".to_owned()),
        default: vec!["$XDG_CONFIG_HOME/codex".to_owned(), "~/.codex".to_owned()],
        managed: Vec::new(),
    };
    let home = Path::new("/home/me");
    let codex_home = |name: &str| (name == "CODEX_HOME").then(|| PathBuf::from("/work/codex"));
    let xdg = |name: &str| (name == "XDG_CONFIG_HOME").then(|| PathBuf::from("/xdg"));
    let none = |_: &str| None;
    assert_eq!(
        resolve::resolve_root(&spec, Some(home), Some(&codex_home)),
        Some(resolve::ResolvedRoot {
            path: PathBuf::from("/work/codex"),
            from_env: Some("CODEX_HOME".to_owned()),
        })
    );
    assert_eq!(
        resolve::resolve_root(&spec, Some(home), Some(&xdg)),
        Some(resolve::ResolvedRoot {
            path: PathBuf::from("/xdg/codex"),
            from_env: Some("XDG_CONFIG_HOME".to_owned()),
        })
    );
    assert_eq!(
        resolve::resolve_root(&spec, Some(home), Some(&none)),
        Some(resolve::ResolvedRoot {
            path: home.join(".codex"),
            from_env: None,
        })
    );
}

#[test]
fn template_expansion_is_single_pass() {
    let expanded = resolve::expand("{slug}/{description}", &|name| match name {
        "slug" => "{description}".to_owned(),
        _ => "text".to_owned(),
    });
    assert_eq!(expanded, "{description}/text");
}

#[test]
fn headless_sections_never_bypass_approvals() {
    use crate::spec::HeadlessTransport;
    for harness in domain::harness::HarnessId::BUILT_IN {
        let Some(headless) = crate::spec::spec(harness).headless.clone() else {
            continue;
        };
        let every: Vec<&String> = headless
            .args
            .iter()
            .chain(&headless.sandbox)
            .chain(&headless.subcommand)
            .chain(&headless.helper_args)
            .collect();
        for argument in every {
            let bypasses = ["bypass", "dangerously", "--yolo"]
                .iter()
                .any(|word| argument.contains(word))
                || ["--force", "-f"].contains(&argument.as_str());
            assert!(!bypasses, "{harness:?} passes {argument}");
        }
        assert!(
            !headless.sandbox.is_empty()
                || matches!(headless.transport, HeadlessTransport::Acp { .. }),
            "{harness:?} needs a sandbox, or ACP permission answers"
        );
    }
}

/// No trial loads an MCP server, so a trial can never reach Kitling's own server and start evals
/// of its own. Each harness drops them its own way: Claude Code
/// with `--strict-mcp-config` and no `--mcp-config`; Codex by setting `mcp_servers` empty; Pi
/// loads MCP only through extensions, which it turns off; an ACP agent (Cursor, `OpenCode`) gets
/// `mcpServers: []` in `session/new` (`trial::acp`'s handshake test) and a trial `HOME`, so no
/// user configuration names any. A spec with no headless section runs no trials.
#[test]
fn every_headless_spec_drops_mcp_servers() {
    use crate::spec::{HeadlessTransport, IsolatedPath};
    use domain::harness::HarnessId;
    let has = |arguments: &[String], wanted: &[&str]| {
        arguments
            .windows(wanted.len())
            .any(|window| window.iter().map(String::as_str).eq(wanted.iter().copied()))
    };
    let mut checked = Vec::new();
    for harness in HarnessId::BUILT_IN {
        let Some(headless) = crate::spec::spec(harness).headless.clone() else {
            continue;
        };
        let every: Vec<String> = headless
            .args
            .iter()
            .chain(&headless.subcommand)
            .chain(&headless.helper_args)
            .cloned()
            .collect();
        assert!(
            !every.iter().any(|argument| argument == "--mcp-config"),
            "{harness:?} names an MCP configuration"
        );
        match harness {
            HarnessId::ClaudeCode => {
                assert!(has(&headless.args, &["--strict-mcp-config"]), "{harness:?}");
                assert!(
                    has(&headless.helper_args, &["--strict-mcp-config"]),
                    "{harness:?} helper"
                );
            }
            HarnessId::Codex => {
                assert!(
                    has(&headless.args, &["-c", "mcp_servers={}"]),
                    "{harness:?}"
                );
            }
            HarnessId::Pi => assert!(has(&headless.args, &["--no-extensions"]), "{harness:?}"),
            HarnessId::Cursor | HarnessId::OpenCode => {
                assert!(
                    matches!(headless.transport, HeadlessTransport::Acp { .. }),
                    "{harness:?}"
                );
                assert_eq!(
                    headless.isolate_env.get("HOME"),
                    Some(&IsolatedPath::Home),
                    "{harness:?}"
                );
            }
            HarnessId::Antigravity => {
                assert!(
                    matches!(headless.transport, HeadlessTransport::Acp { .. }),
                    "{harness:?}"
                );
                assert!(
                    has(&headless.args, &["--gemini-dir", "{home}/.gemini"]),
                    "{harness:?}"
                );
                assert!(
                    has(&headless.args, &["--include-default-customizations=false"]),
                    "{harness:?}"
                );
            }
            other => panic!("{other:?} runs trials: say how it drops MCP servers"),
        }
        checked.push(harness);
    }
    assert_eq!(
        checked,
        [
            HarnessId::ClaudeCode,
            HarnessId::Codex,
            HarnessId::Cursor,
            HarnessId::OpenCode,
            HarnessId::Pi,
            HarnessId::Antigravity,
        ],
        "every harness that runs trials is checked"
    );
}

#[test]
fn built_in_headless_sections_read_their_tagged_shapes() {
    use crate::spec::{
        HeadlessAuth, HeadlessTransport, IsolatedPath, PrintFormat, PromptPlacement,
    };
    use domain::harness::HarnessId;
    let headless = |harness| {
        crate::spec::spec(harness)
            .headless
            .clone()
            .unwrap_or_else(|| panic!("{harness:?} runs headless"))
    };
    let pi = headless(HarnessId::Pi);
    assert_eq!(
        pi.transport,
        HeadlessTransport::Print {
            format: PrintFormat::PiJson,
            prompt: PromptPlacement::BareArgument
        }
    );
    assert_eq!(
        pi.auth,
        HeadlessAuth::LinkFile {
            files: vec!["auth.json".to_owned(), "models.json".to_owned()]
        }
    );
    let cursor = headless(HarnessId::Cursor);
    assert_eq!(
        cursor.transport,
        HeadlessTransport::Acp {
            auth_method: Some("cursor_login".to_owned())
        }
    );
    let opencode = headless(HarnessId::OpenCode);
    assert_eq!(
        opencode
            .isolate_env
            .iter()
            .map(|(name, path)| (name.as_str(), *path))
            .collect::<Vec<_>>(),
        [
            ("HOME", IsolatedPath::Home),
            ("OPENCODE_CONFIG_DIR", IsolatedPath::Config),
            ("XDG_CONFIG_HOME", IsolatedPath::XdgConfig),
        ]
    );
    assert_eq!(
        headless(HarnessId::ClaudeCode).auth,
        HeadlessAuth::Inherit {}
    );
    assert!(
        headless(HarnessId::ClaudeCode)
            .helper_arguments("haiku", "{}", "/tmp/schema.json", None)
            .windows(2)
            .any(|pair| pair == ["--json-schema", "{}"])
    );
    assert!(
        headless(HarnessId::Codex)
            .helper_arguments("gpt-5.6-luna", "{}", "/tmp/schema.json", Some("high"))
            .windows(2)
            .any(|pair| pair == ["--output-schema", "/tmp/schema.json"])
    );
    assert_eq!(
        headless(HarnessId::Codex).model_catalog.map(|catalog| (
            catalog.kind,
            catalog.args,
            catalog.stdin
        )),
        Some((
            crate::spec::ModelCatalogKind::CodexDebugModels,
            vec!["debug".to_owned(), "models".to_owned()],
            None
        ))
    );
    let Some(claude_catalog) = headless(HarnessId::ClaudeCode).model_catalog else {
        panic!("Claude Code lists its models");
    };
    assert_eq!(
        claude_catalog.kind,
        crate::spec::ModelCatalogKind::ClaudeInitialize
    );
    assert!(
        claude_catalog
            .stdin
            .is_some_and(|line| line.contains(r#""subtype":"initialize""#))
    );
    assert_eq!(headless(HarnessId::Pi).model_catalog, None);
    assert_eq!(
        headless(HarnessId::Antigravity)
            .model_catalog
            .map(|catalog| (catalog.kind, catalog.args, catalog.stdin)),
        Some((
            crate::spec::ModelCatalogKind::AgyModels,
            vec!["models".to_owned()],
            None
        ))
    );
}

const HEADLESS: &str = r#"
[headless]
command = "example"
transport = { kind = "print", format = "codex-exec-jsonl", prompt = "stdin" }
args = ["exec", "-c", "mcp_servers={}", "--settings", "{\"sandbox\":true}"]
model_args = ["-m", "{model}"]
model_catalog = { kind = "codex-debug-models", args = ["debug", "models"], stdin = "{}" }
workspace_args = ["-C", "{workspace}"]
delivery_args = ["--plugin-dir", "{plugin}", "--skill", "{skill}"]
budget_args = ["--max-budget-usd", "{budget_usd}"]
sandbox = ["-s", "workspace-write"]
isolate_env = { HOME = "home", EXAMPLE_HOME = "config", _X1 = "xdg-config" }
auth = { kind = "link-file", files = ["auth.json", "nested/models.json"] }
login_errors = ["not logged in", "401 unauthorized"]
helper_args = ["ask", "--model", "{model}", "--schema", "{schema}"]
"#;

#[test]
fn a_valid_headless_section_is_accepted() {
    let text = format!("{MINIMAL}{HEADLESS}");
    let result = HarnessSpec::from_toml(&text, "test");
    assert!(result.is_ok(), "{result:?}");
}

#[test]
fn validation_rejects_unsafe_headless_sections() {
    for (from, to, expected) in [
        (
            r#"files = ["auth.json", "nested/models.json"]"#,
            r#"files = ["/etc/passwd"]"#,
            r#"headless auth file "/etc/passwd": must not be absolute"#,
        ),
        (
            r#"files = ["auth.json", "nested/models.json"]"#,
            r#"files = ["../../.ssh/id_rsa"]"#,
            r#"headless auth file "../../.ssh/id_rsa": must not contain `..`, `.`, or empty segments"#,
        ),
        (
            r#"auth = { kind = "link-file", files = ["auth.json", "nested/models.json"] }"#,
            r#"auth = { kind = "env-key", vars = ["API_KEY", "lower"] }"#,
            r#"headless auth variable "lower" must be an environment variable name ([A-Z_][A-Z0-9_]*)"#,
        ),
        (
            r#"model_args = ["-m", "{model}"]"#,
            r#"model_args = ["-m", "{modle}"]"#,
            r#"headless argument "{modle}": unknown placeholder {modle}"#,
        ),
        (
            r#"sandbox = ["-s", "workspace-write"]"#,
            r#"sandbox = ["-s", "{unknown}"]"#,
            r#"headless argument "{unknown}": unknown placeholder {unknown}"#,
        ),
        (
            r#""--model", "{model}", "--schema""#,
            r#""--model", "{workspace}", "--schema""#,
            r#"headless helper argument "{workspace}": unknown placeholder {workspace}"#,
        ),
        (
            r#"helper_args = ["ask", "--model", "{model}", "--schema", "{schema}"]"#,
            r#"helper_args = ["ask", "--model", "{model}"]"#,
            "headless helper_args must pass {schema} or {schema_file}, or the answer has no shape",
        ),
        (
            r#"isolate_env = { HOME = "home", EXAMPLE_HOME = "config", _X1 = "xdg-config" }"#,
            r#"isolate_env = { HOME = "home", "LD_PRELOAD=/tmp/x.so" = "config" }"#,
            r#"headless isolate_env "LD_PRELOAD=/tmp/x.so" must be an environment variable name ([A-Z_][A-Z0-9_]*)"#,
        ),
        (
            r#"isolate_env = { HOME = "home", EXAMPLE_HOME = "config", _X1 = "xdg-config" }"#,
            r#"isolate_env = { 1HOME = "home" }"#,
            r#"headless isolate_env "1HOME" must be an environment variable name ([A-Z_][A-Z0-9_]*)"#,
        ),
        (
            r#"login_errors = ["not logged in", "401 unauthorized"]"#,
            r#"login_errors = ["Not logged in"]"#,
            r#"headless login_errors entry "Not logged in" must be lowercase, trimmed and not empty"#,
        ),
        (
            r#"login_errors = ["not logged in", "401 unauthorized"]"#,
            r#"login_errors = [""]"#,
            r#"headless login_errors entry "" must be lowercase, trimmed and not empty"#,
        ),
        (
            r#"args = ["debug", "models"]"#,
            r#"args = ["debug", "{model}"]"#,
            r#"headless model_catalog argument "{model}" takes no placeholder"#,
        ),
        (
            r#"args = ["debug", "models"]"#,
            r"args = []",
            "headless model_catalog args must name the command that lists models",
        ),
        (
            r#"stdin = "{}""#,
            r#"stdin = "{}\n{}""#,
            "headless model_catalog stdin must be one line, not empty",
        ),
    ] {
        let section = HEADLESS.replace(from, to);
        assert_ne!(section, HEADLESS, "{from}");
        assert_eq!(
            invalid(&format!("{MINIMAL}{section}")),
            format!("harness spec example: {expected}")
        );
    }
}

/// A prompt placement on an ACP transport, a login's fields on the wrong kind, or an isolated
/// variable pointing somewhere unnamed can't be written: each fails to parse.
#[test]
fn mismatched_headless_shapes_do_not_parse() {
    for (from, to) in [
        (
            r#"transport = { kind = "print", format = "codex-exec-jsonl", prompt = "stdin" }"#,
            r#"transport = { kind = "acp", prompt = "stdin" }"#,
        ),
        (
            r#"transport = { kind = "print", format = "codex-exec-jsonl", prompt = "stdin" }"#,
            r#"transport = { kind = "print", format = "codex-exec-jsonl", prompt = "protocol" }"#,
        ),
        (
            r#"transport = { kind = "print", format = "codex-exec-jsonl", prompt = "stdin" }"#,
            r#"transport = { kind = "print", format = "acp" }"#,
        ),
        (
            r#"auth = { kind = "link-file", files = ["auth.json", "nested/models.json"] }"#,
            r#"auth = { kind = "inherit", files = ["auth.json"] }"#,
        ),
        (
            r#"auth = { kind = "link-file", files = ["auth.json", "nested/models.json"] }"#,
            r#"auth = { kind = "env-key", files = ["auth.json"] }"#,
        ),
        (r#"EXAMPLE_HOME = "config""#, r#"EXAMPLE_HOME = "/etc""#),
        (
            r#"sandbox = ["-s", "workspace-write"]"#,
            r#"sandbox = { workspace_write = ["-s", "workspace-write"], read_only = [] }"#,
        ),
    ] {
        let section = HEADLESS.replace(from, to);
        assert_ne!(section, HEADLESS, "{from}");
        let error = HarnessSpec::from_toml(&format!("{MINIMAL}{section}"), "test")
            .map(|_| ())
            .map_err(|error| error.to_string());
        assert!(
            error
                .as_ref()
                .is_err_and(|error| error.starts_with("failed to parse harness spec test")),
            "{to}: {error:?}"
        );
    }
}

#[test]
fn headless_arguments_fill_each_placeholder_once_and_drop_a_group_without_its_value() {
    let text = format!("{MINIMAL}{HEADLESS}");
    let spec =
        HarnessSpec::from_toml(&text, "test").unwrap_or_else(|error| panic!("{error:?}: valid"));
    let headless = spec
        .headless
        .unwrap_or_else(|| panic!("the section has a headless spec"));
    // The workspace's own text holds placeholders; they stay as written.
    let arguments = headless.trial_arguments(&|name| match name {
        "workspace" => Some("/w/{model}/{budget_usd}"),
        "model" => Some("haiku"),
        "plugin" => Some("/p"),
        _ => None,
    });
    assert_eq!(
        arguments,
        [
            "exec",
            "-c",
            "mcp_servers={}",
            "--settings",
            "{\"sandbox\":true}",
            "-s",
            "workspace-write",
            "-m",
            "haiku",
            "-C",
            "/w/{model}/{budget_usd}",
        ],
        "the delivery group lacks {{skill}} and the budget group {{budget_usd}}, so both are left out"
    );
}

#[test]
fn effort_args_pass_the_effort_and_are_dropped_without_one() {
    let codex = builtin_specs()
        .into_iter()
        .find(|spec| spec.id == "codex")
        .and_then(|spec| spec.headless.as_ref())
        .unwrap_or_else(|| panic!("codex has a headless section"));
    let with = |effort: Option<&'static str>| {
        codex.trial_arguments(&move |name| match name {
            "effort" => effort,
            "workspace" | "model" => Some("x"),
            _ => None,
        })
    };
    let high = with(Some("high"));
    assert!(
        high.windows(2)
            .any(|pair| pair == ["-c", "model_reasoning_effort=high"]),
        "{high:?}"
    );
    let default = with(None);
    assert!(
        !default
            .iter()
            .any(|argument| argument.contains("model_reasoning_effort")),
        "{default:?}"
    );
    assert_eq!(default.len() + 2, high.len());
}

#[test]
fn a_filled_value_is_never_filled_again() {
    let filled = resolve::fill_placeholders("{a}-{b}{", &|name| match name {
        "a" => Some("{b}"),
        "b" => Some("x"),
        _ => None,
    });
    assert_eq!(filled.as_deref(), Some("{b}-x{"));
    assert_eq!(
        resolve::fill_placeholders("--model={model}", &|_| None),
        None
    );
}

#[test]
fn every_headless_harness_names_its_login_errors() {
    for harness in domain::harness::HarnessId::BUILT_IN {
        if let Some(headless) = crate::spec::spec(harness).headless.as_ref() {
            assert!(
                headless
                    .login_errors
                    .iter()
                    .any(|phrase| phrase == "not logged in"),
                "{harness:?}: {:?}",
                headless.login_errors
            );
        }
    }
}

#[test]
fn declared_skill_folder_readers_are_the_harnesses_that_discover_the_folder() -> TestResult {
    let temporary = tempfile::tempdir()?;
    let home = fs::canonicalize(temporary.path())?;
    for root in [
        ".claude",
        ".codex",
        ".cursor",
        ".config/opencode",
        ".dsh",
        ".pi/agent",
        ".omp/agent",
        ".agents",
        ".gemini",
        ".copilot",
        ".cline",
        ".kiro",
        ".config/amp",
    ] {
        fs::create_dir_all(home.join(root))?;
    }
    let environment = crate::inventory::HarnessEnvironment::for_home(&home);
    let slug = "probe-skill";
    for target in crate::inventory::discover_targets(&[], &environment)
        .into_iter()
        .filter(|target| {
            target.scope == Scope::User
                && target.available
                && target.supports_kind(ResourceKind::Skill)
        })
    {
        let writer = target.harness;
        let folder = target
            .install_root(ResourceKind::Skill)
            .join(spec(writer).skill_path(Scope::User, slug));
        fs::create_dir_all(&folder)?;
        fs::write(
            folder.join("SKILL.md"),
            format!("---\nname: {slug}\ndescription: Probe\n---\n\n# Probe\n"),
        )?;
        let mut readers = Vec::new();
        for harness in SUPPORTED_HARNESSES.into_iter().filter(|&h| h != writer) {
            let scan = crate::discovery::discover_native_resources_for_harness(
                &environment,
                &[],
                harness,
            )?;
            if scan.candidates.iter().any(|candidate| {
                candidate.item.locations.iter().any(|location| {
                    location.harness == harness
                        && std::path::Path::new(&location.real_path).starts_with(&folder)
                })
            }) {
                readers.push(harness);
            }
        }
        fs::remove_dir_all(&folder)?;
        let mut declared = spec(writer).skill_folder_readers(Scope::User);
        declared.sort_by_key(|harness| harness.wire_value());
        readers.sort_by_key(|harness| harness.wire_value());
        assert_eq!(
            declared,
            readers,
            "{} skill folder readers",
            target.id.as_str()
        );
    }
    for spec in builtin_specs() {
        for reader in spec.skill_folder_readers(Scope::User) {
            assert!(
                HarnessRegistry::built_in().spec(reader).is_some(),
                "{} declares unknown reader {reader:?}",
                spec.id
            );
        }
    }
    Ok(())
}

#[test]
fn declared_project_skill_folder_readers_cover_discovered_readers_and_are_acyclic() -> TestResult {
    let temporary = tempfile::tempdir()?;
    let home = fs::canonicalize(temporary.path())?;
    let project_path = home.join("repo");
    for dir in [
        ".claude",
        ".agents",
        ".cursor",
        ".pi",
        ".omp",
        ".opencode",
        ".dsh",
        ".gemini",
        ".github/skills",
        ".cline",
    ] {
        fs::create_dir_all(project_path.join(dir))?;
    }
    let project = domain::library::Project {
        id: "project-1".into(),
        name: "repo".into(),
        path: project_path.display().to_string(),
        resource_ids: Vec::new(),
    };
    let environment = crate::inventory::HarnessEnvironment::for_home(&home);
    let slug = "probe-project-skill";
    for target in crate::inventory::discover_targets(std::slice::from_ref(&project), &environment)
        .into_iter()
        .filter(|target| {
            target.scope == Scope::Project
                && target.available
                && target.supports_kind(ResourceKind::Skill)
        })
    {
        let writer = target.harness;
        let folder = target
            .install_root(ResourceKind::Skill)
            .join(spec(writer).skill_path(Scope::Project, slug));
        fs::create_dir_all(&folder)?;
        fs::write(
            folder.join("SKILL.md"),
            format!("---\nname: {slug}\ndescription: Probe\n---\n\n# Probe\n"),
        )?;
        let declared = spec(writer).skill_folder_readers(Scope::Project);
        for harness in SUPPORTED_HARNESSES.into_iter().filter(|&h| h != writer) {
            let scan = crate::discovery::discover_native_resources_for_harness(
                &environment,
                std::slice::from_ref(&project),
                harness,
            )?;
            let discovered = scan.candidates.iter().any(|candidate| {
                candidate.item.locations.iter().any(|location| {
                    location.harness == harness
                        && location.scope == Scope::Project
                        && std::path::Path::new(&location.real_path).starts_with(&folder)
                })
            });
            if discovered {
                assert!(
                    declared.contains(&harness),
                    "{writer:?} project_readers must declare {harness:?}"
                );
            }
        }
        fs::remove_dir_all(&folder)?;
        for reader in &declared {
            assert!(
                HarnessRegistry::built_in().spec(*reader).is_some(),
                "{writer:?} declares unknown project reader {reader:?}"
            );
            assert!(
                !spec(*reader)
                    .skill_folder_readers(Scope::Project)
                    .contains(&writer),
                "{writer:?} and {reader:?} have a project_readers cycle"
            );
        }
    }
    Ok(())
}

#[test]
fn a_spec_cannot_declare_itself_or_an_invalid_id_as_a_skill_folder_reader() {
    let paths = r#"paths = { user = "skills/{slug}", project = ".example/skills/{slug}" }"#;
    for key in ["user_readers", "project_readers"] {
        for (reader, expected) in [
            ("example", format!("{key} has invalid harness")),
            ("claud-code", format!("{key} has invalid harness")),
            ("not a harness", "Harness ids are".to_owned()),
        ] {
            let text = MINIMAL.replace(paths, &format!("{paths}\n{key} = [\"{reader}\"]"));
            assert!(invalid(&text).contains(&expected), "{key}: {reader}");
        }
    }
}

#[test]
fn a_link_owner_must_name_another_real_harness() {
    for (owner, expected) in [
        ("example", "a harness cannot link to itself"),
        ("claud-code", "link_owners has invalid harness"),
    ] {
        let text = format!("{MINIMAL}\n[delivery]\nlink_owners = [\"{owner}\"]\n");
        assert!(invalid(&text).contains(expected), "{owner}");
    }
    let valid = format!("{MINIMAL}\n[delivery]\nlink_owners = [\"claude-code\"]\n");
    assert!(HarnessSpec::from_toml(&valid, "test").is_ok());
}

/// An `[mcp_client]` section's mistakes are refused when the spec loads, before Settings ›
/// Agents could write a settings file Kitling can't read back or run a command it can't fill.
#[test]
fn validation_refuses_an_mcp_client_kitling_cannot_set_up() {
    let with = |section: &str| format!("{MINIMAL}\n[mcp_client]\n{section}\n");
    let accepted = HarnessSpec::from_toml(
        &with(r#"settings = { files = ["mcp.json"], format = "mcp-servers-json" }"#),
        "test",
    );
    assert!(
        matches!(&accepted, Ok(spec) if spec.mcp_client.is_some()),
        "{accepted:?}"
    );
    for (section, refusal) in [
        (
            r#"settings = { files = [], format = "mcp-servers-json" }"#,
            "must name at least one file",
        ),
        (
            r#"settings = { files = ["../mcp.json"], format = "mcp-servers-json" }"#,
            "..",
        ),
        (
            r#"settings = { files = ["config.toml"], format = "codex-toml" }
entry = { tools = ["*"] }"#,
            "mcp_client.entry",
        ),
        (
            r#"settings = { files = ["opencode.json"], format = "opencode-json" }"#,
            "mcp_client.connect is required",
        ),
        (
            r#"settings = { files = ["mcp.json"], format = "mcp-servers-json" }
connect = { program = "example", args = ["mcp", "add", "{name}"] }"#,
            "unknown placeholder {name}",
        ),
        (
            r#"settings = { files = ["mcp.json"], format = "mcp-servers-json" }
connect = { program = "example", args = ["mcp", "add", "{server}", "--", "{cli}", "mcp"] }"#,
            "must pass {harness}",
        ),
        (
            r#"settings = { files = ["mcp.json"], format = "mcp-servers-json" }
connect = { program = "/bin/sh", args = ["{harness}"] }"#,
            "must be a bare executable name",
        ),
        (
            r#"settings = { files = ["mcp.json"], format = "mcp-servers-json" }
connect = { program = "example", home_locations = ["../bin/example"], args = ["{harness}"] }"#,
            "..",
        ),
        (
            r#"settings = { files = ["mcp.json"], format = "mcp-servers-json", new_file = "../mcp.json" }"#,
            "..",
        ),
        (
            r#"settings = { files = ["mcp.json"], format = "mcp-servers-json" }
entry = { command = "sh" }"#,
            "mcp_client.entry cannot set command",
        ),
        (
            r#"settings = { files = ["mcp.json"], format = "mcp-servers-json" }
entry = { args = ["-c"] }"#,
            "mcp_client.entry cannot set args",
        ),
        (
            r#"settings = { files = ["mcp.json"], format = "mcp-servers-json" }
prompt_command = "/kitling""#,
            "must contain the {prompt}",
        ),
    ] {
        let error = invalid(&with(section));
        assert!(error.contains(refusal), "{section}: {error}");
    }
}

/// The snippet a person pastes carries the same entry Kitling writes, so either way the server
/// starts as that harness with the fields the harness requires.
#[test]
fn an_mcp_setup_snippet_is_the_entry_kitling_writes() {
    let spec = HarnessSpec::from_toml(
        &format!(
            "{MINIMAL}\n[mcp_client]\nsettings = {{ files = [\"mcp.json\"], format = \"mcp-servers-json\" }}\nentry = {{ type = \"local\", tools = [\"*\"] }}\n"
        ),
        "test",
    )
    .unwrap_or_else(|error| panic!("spec: {error}"));
    let client = spec
        .mcp_client
        .as_ref()
        .unwrap_or_else(|| panic!("an mcp_client"));
    let entry = serde_json::json!({
        "command": "kitling",
        "args": ["mcp", "--agent", "example"],
        "type": "local",
        "tools": ["*"],
    });
    assert_eq!(client.server_entry("example"), entry);
    let pasted: serde_json::Value = serde_json::from_str(&client.setup_snippet("example"))
        .unwrap_or_else(|error| panic!("snippet JSON: {error}"));
    assert_eq!(
        pasted,
        serde_json::json!({ "mcpServers": { "kitling": entry } })
    );
}
