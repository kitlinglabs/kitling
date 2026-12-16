//! Harness spec validation: internal references, path safety, templates, and codec ids.

use super::{
    FieldTemplate, HOME_ROOT, HarnessSpec, HeadlessAuth, HeadlessSpec, PLUGIN_ROOT, PRIMARY_ROOT,
    ScopePaths, SpecError,
};
use super::{codec, resolve};
use domain::{harness::HarnessId, resource::ResourceKind};
use std::collections::BTreeSet;
use std::path::{Component, Path};

const MAX_LISTING_BUDGET_CHARS: u64 = 10_000_000;

impl HarnessSpec {
    fn invalid(&self, message: impl Into<String>) -> SpecError {
        SpecError::Invalid {
            id: self.id.clone(),
            message: message.into(),
        }
    }

    /// Validates internal references, path safety, and codec ids.
    #[allow(clippy::too_many_lines)]
    pub fn validate(&self) -> Result<(), SpecError> {
        if HarnessId::parse(&self.id).is_err() {
            return Err(
                self.invalid("id must be a Harness id: lowercase ASCII letters, digits, or `-_.:`")
            );
        }
        if self.name.trim().is_empty() {
            return Err(self.invalid("name must not be empty"));
        }
        if let Some(url) = &self.install_url
            && url
                .strip_prefix("https://")
                .is_none_or(|rest| rest.is_empty() || rest.contains(char::is_whitespace))
        {
            return Err(self.invalid("install_url must be an https address"));
        }
        if let Some(command) = &self.skill_command
            && !command.contains(super::SKILL_COMMAND_SLUG)
        {
            return Err(self.invalid("skill_command must contain the Skill's {slug}"));
        }
        if self.skills_only && self.kinds != [ResourceKind::Skill] {
            return Err(self.invalid("a skills_only harness lists exactly kinds = [\"skill\"]"));
        }
        let mut kinds = BTreeSet::new();
        for kind in &self.kinds {
            if !kinds.insert(format!("{kind:?}")) {
                return Err(self.invalid(format!("kind {kind:?} is listed twice")));
            }
        }
        for kind in [
            ResourceKind::Skill,
            ResourceKind::Agent,
            ResourceKind::Command,
            ResourceKind::Instruction,
        ] {
            let declared = self.kind_codec(kind).is_some();
            if declared != self.supports_kind(kind) {
                return Err(self.invalid(format!(
                    "kind {kind:?} must be listed in `kinds` exactly when its section is present"
                )));
            }
            if let Some(codec_id) = self.kind_codec(kind) {
                self.known_codec(codec_id)?;
            }
        }
        if !self.roots.contains_key(PRIMARY_ROOT) {
            return Err(self.invalid("the `config` root is required"));
        }
        if self.roots.contains_key(HOME_ROOT) || self.roots.contains_key(PLUGIN_ROOT) {
            return Err(self.invalid("the `home` and `plugin` root names are reserved"));
        }
        for (name, root) in &self.roots {
            if let Some(env) = &root.env {
                validate_env_name(env)
                    .map_err(|message| self.invalid(format!("root {name}: {message}")))?;
            }
            if root.env.is_none() && root.default.is_empty() {
                return Err(self.invalid(format!("root {name} has no env override or default")));
            }
            for candidate in &root.default {
                validate_root_candidate(candidate)
                    .map_err(|message| self.invalid(format!("root {name}: {message}")))?;
            }
            for folder in &root.managed {
                validate_relative(folder, false)
                    .map_err(|message| self.invalid(format!("root {name} managed: {message}")))?;
            }
        }
        for reference in self.user.discover.iter().chain(&self.user.watch) {
            self.known_root(&reference.root)?;
        }
        for reference in &self.user.layouts {
            match (&reference.root, &reference.dir_name) {
                (Some(root), None) => self.known_root(root)?,
                (None, Some(name)) => validate_relative(name, false)
                    .map_err(|message| self.invalid(format!("dir_name {name}: {message}")))?,
                _ => {
                    return Err(
                        self.invalid("a user layout matches exactly one of root or dir_name")
                    );
                }
            }
            self.known_layout(&reference.layout)?;
        }
        self.known_layout(&self.user.default_layout)?;
        if let Some(plugin) = &self.user.plugin {
            self.safe(&plugin.path, false)?;
            if HarnessId::parse(&plugin.name).is_err() || plugin.name.contains(':') {
                return Err(
                    self.invalid("plugin name must be lowercase ASCII letters, digits, or `-_.`")
                );
            }
            self.safe(&plugin.manifest, false)?;
        }
        if self.user.targets.is_empty() {
            return Err(self.invalid("at least one user target is required"));
        }
        let mut identities = BTreeSet::new();
        for target in &self.user.targets {
            if !identities.insert(target.identity.as_str()) {
                return Err(self.invalid(format!("duplicate user target {}", target.identity)));
            }
            self.known_root(&target.root)?;
            for root in [
                &target.install.skill,
                &target.install.agent,
                &target.install.command,
                &target.install.instruction,
            ]
            .into_iter()
            .flatten()
            {
                self.known_root(root)?;
            }
            if let Some(kinds) = &target.kinds
                && let Some(kind) = kinds.iter().find(|kind| !self.supports_kind(**kind))
            {
                return Err(self.invalid(format!("user target delivers unsupported kind {kind:?}")));
            }
        }
        for path in self
            .project
            .config_dirs
            .iter()
            .chain(&self.project.removal_roots)
        {
            self.safe(path, false)?;
        }
        // A harness with no Project folder of its own (a skills-only one, or a spec added in
        // Settings with no "In each project" folder) lists no project layout.
        for reference in &self.project.layouts {
            self.known_layout(&reference.layout)?;
            for path in reference.prefix.iter().chain(&reference.require_dir) {
                self.safe(path, false)?;
            }
            match (&reference.require_dir, &reference.otherwise) {
                (Some(_), Some(otherwise)) => self.known_layout(otherwise)?,
                (None, None) => {}
                _ => return Err(self.invalid("require_dir and otherwise must be set together")),
            }
        }
        for (name, layout) in &self.layouts {
            let paths = [&layout.base, &layout.skills]
                .into_iter()
                .chain(&layout.additional_skills)
                .chain(&layout.agents)
                .chain(&layout.commands);
            for path in paths {
                self.safe(path, true)
                    .map_err(|_| self.invalid(format!("layout {name} has unsafe path {path}")))?;
            }
            for path in &layout.instruction_roots {
                if path != resolve::PARENT {
                    self.safe(path, true)?;
                }
            }
            for file in &layout.instruction_files {
                self.safe(file, false)?;
            }
            for extension in [&layout.agent_extension, &layout.command_extension] {
                if extension.is_empty() || extension.contains(['/', '.', '\\']) {
                    return Err(
                        self.invalid(format!("layout {name} has invalid extension {extension}"))
                    );
                }
            }
        }
        if let Some(skill) = &self.skill {
            self.scope_paths(&skill.paths)?;
            for reader in &skill.user_readers {
                if reader.wire_value() == self.id || !names_a_harness(*reader) {
                    return Err(self.invalid(format!("user_readers has invalid harness {reader}")));
                }
            }
            for reader in &skill.project_readers {
                if reader.wire_value() == self.id || !names_a_harness(*reader) {
                    return Err(
                        self.invalid(format!("project_readers has invalid harness {reader}"))
                    );
                }
            }
            for supplemental in &skill.supplemental {
                self.safe(&supplemental.path, false)?;
                self.known_codec(&supplemental.codec)?;
                self.fields(&supplemental.fields)?;
                if let Some(key) = &supplemental.model_invocation_key
                    && !supplemental.fields.iter().any(|field| &field.key == key)
                {
                    return Err(self.invalid(format!("model_invocation_key {key} is not a field")));
                }
            }
        }
        if let Some(agent) = &self.agent {
            self.scope_paths(&agent.paths)?;
            self.fields(&agent.fields)?;
            self.template(agent.body.as_deref().unwrap_or_default())?;
        }
        if let Some(command) = &self.command {
            for target in [&command.user, &command.project] {
                self.safe(&target.path, false)?;
                self.template(&target.path)?;
            }
            self.fields(&command.fields)?;
            self.template(command.body.as_deref().unwrap_or_default())?;
        }
        if let Some(instruction) = &self.instruction {
            self.scope_paths(&instruction.paths)?;
            if let Some(file) = &instruction.user_override {
                self.safe(file, false)?;
            }
        }
        for owner in &self.delivery.link_owners {
            if owner.wire_value() == self.id {
                return Err(self.invalid("a harness cannot link to itself"));
            }
            if !names_a_harness(*owner) {
                return Err(self.invalid(format!("link_owners has invalid harness {owner}")));
            }
        }
        for descriptor in &self.runtime {
            self.safe(&descriptor.path, false)?;
        }
        let mut source_ids = BTreeSet::new();
        for source in &self.usage {
            if engine::usage::UsageSourceId::try_new(source.source_id.as_str()).is_err()
                || !source_ids.insert(source.source_id.as_str())
            {
                return Err(self.invalid(format!(
                    "usage source id {:?} is invalid or duplicated",
                    source.source_id
                )));
            }
            self.known_root(&source.root)?;
            self.safe(&source.path, false)?;
            if source
                .listing_budget_chars
                .is_some_and(|budget| budget == 0 || budget > MAX_LISTING_BUDGET_CHARS)
            {
                return Err(self.invalid(format!(
                    "usage listing_budget_chars must be between 1 and {MAX_LISTING_BUDGET_CHARS}"
                )));
            }
        }
        if let Some(plugins) = &self.plugins {
            self.known_root(&plugins.root)?;
            for path in [Some(&plugins.cache), Some(&plugins.user_settings)]
                .into_iter()
                .chain([
                    plugins.records.as_ref(),
                    plugins.marketplaces.as_ref(),
                    plugins.marketplace_clones.as_ref(),
                ])
                .flatten()
                .chain(&plugins.project_settings)
                .chain(
                    plugins
                        .catalog
                        .iter()
                        .flat_map(|catalog| [&catalog.folder, &catalog.file]),
                )
            {
                self.safe(path, false)?;
            }
            if let Some(kind) = plugins.kinds.iter().find(|kind| {
                !matches!(
                    kind,
                    ResourceKind::Skill | ResourceKind::Agent | ResourceKind::Command
                ) || !self.kinds.contains(kind)
            }) {
                return Err(self.invalid(format!(
                    "plugin member kind {kind:?} must be a skill, agent, or command the harness supports"
                )));
            }
            if plugins
                .bundled_marketplaces
                .iter()
                .any(|name| name.trim().is_empty())
            {
                return Err(self.invalid("bundled marketplace names must not be empty"));
            }
            if let Some(managed) = &plugins.managed {
                for folder in [&managed.macos, &managed.linux, &managed.windows]
                    .into_iter()
                    .flatten()
                {
                    if !std::path::Path::new(folder).is_absolute() && !folder.contains(":\\") {
                        return Err(self.invalid(format!(
                            "managed settings folder {folder:?} must be absolute"
                        )));
                    }
                }
                for path in std::iter::once(&managed.settings).chain(&managed.drop_ins) {
                    self.safe(path, false)?;
                }
            }
        }
        if let Some(headless) = &self.headless {
            headless.validate(&self.id)?;
        }
        if let Some(unread) = &self.unread_plugins {
            self.safe(&unread.path, false)?;
        }
        if let Some(client) = &self.mcp_client {
            self.mcp_client(client)?;
        }
        for command in &self.detect.commands {
            if !is_single_name(command) || command.chars().any(char::is_whitespace) {
                return Err(self.invalid(format!(
                    "detect.commands entry {command:?} must be a bare executable name"
                )));
            }
        }
        for app in &self.detect.apps {
            if !is_single_name(app)
                || !Path::new(app)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
            {
                return Err(self.invalid(format!(
                    "detect.apps entry {app:?} must be a .app bundle name"
                )));
            }
        }
        for extension in &self.detect.extensions {
            if !is_single_name(extension) || extension.chars().any(char::is_whitespace) {
                return Err(self.invalid(format!(
                    "detect.extensions entry {extension:?} must be an extension directory prefix"
                )));
            }
        }
        Ok(())
    }
    fn known_root(&self, name: &str) -> Result<(), SpecError> {
        if name == HOME_ROOT
            || (name == PLUGIN_ROOT && self.user.plugin.is_some())
            || self.roots.contains_key(name)
        {
            Ok(())
        } else {
            Err(self.invalid(format!("unknown root {name}")))
        }
    }

    fn known_layout(&self, name: &str) -> Result<(), SpecError> {
        if self.layouts.contains_key(name) {
            Ok(())
        } else {
            Err(self.invalid(format!("unknown layout {name}")))
        }
    }

    fn known_codec(&self, id: &str) -> Result<(), SpecError> {
        if codec::codec(id).is_some() {
            Ok(())
        } else {
            Err(self.invalid(format!("unknown codec {id}")))
        }
    }

    fn mcp_client(&self, client: &super::mcp_client::McpClientSpec) -> Result<(), SpecError> {
        let settings = &client.settings;
        if settings.files.is_empty() {
            return Err(self.invalid("mcp_client.settings.files must name at least one file"));
        }
        for file in settings.files.iter().chain(&settings.new_file) {
            self.safe(file, true)?;
        }
        if !client.entry.is_empty()
            && settings.format != super::mcp_client::McpSettingsFormat::McpServersJson
        {
            return Err(self.invalid(
                "mcp_client.entry adds fields to an mcp-servers-json entry; this format has none",
            ));
        }
        if let Some(field) = ["command", "args"]
            .into_iter()
            .find(|field| client.entry.contains_key(*field))
        {
            return Err(self.invalid(format!(
                "mcp_client.entry cannot set {field}: Kitling writes how its server starts"
            )));
        }
        if client.connect.is_none() && !settings.format.kitling_edits() {
            return Err(self.invalid(format!(
                "mcp_client.connect is required: Kitling doesn't edit {:?} settings itself",
                settings.format
            )));
        }
        if let Some(connect) = &client.connect {
            if !is_single_name(&connect.program) {
                return Err(self.invalid(format!(
                    "mcp_client.connect.program {:?} must be a bare executable name",
                    connect.program
                )));
            }
            for location in &connect.home_locations {
                self.safe(location, false)?;
            }
            for argument in &connect.args {
                for (name, _) in argument
                    .split('{')
                    .skip(1)
                    .filter_map(|rest| rest.split_once('}'))
                {
                    let placeholder = format!("{{{name}}}");
                    if !super::mcp_client::CONNECT_PLACEHOLDERS.contains(&placeholder.as_str()) {
                        return Err(self.invalid(format!(
                            "mcp_client.connect argument {argument:?}: unknown placeholder {placeholder}"
                        )));
                    }
                }
            }
            if !connect
                .args
                .iter()
                .any(|argument| argument.contains(super::mcp_client::HARNESS_PLACEHOLDER))
            {
                return Err(self.invalid(
                    "mcp_client.connect.args must pass {harness}, so the server knows which \
                     harness it serves",
                ));
            }
        }
        if let Some(command) = &client.prompt_command
            && !command.contains(super::mcp_client::PROMPT)
        {
            return Err(self.invalid("mcp_client.prompt_command must contain the {prompt}"));
        }
        Ok(())
    }

    fn safe(&self, path: &str, allow_dot: bool) -> Result<(), SpecError> {
        validate_relative(path, allow_dot)
            .map_err(|message| self.invalid(format!("path {path:?}: {message}")))
    }

    fn scope_paths(&self, paths: &ScopePaths) -> Result<(), SpecError> {
        for path in std::iter::once(&paths.user).chain(&paths.project) {
            self.safe(path, false)?;
            self.template(path)?;
        }
        Ok(())
    }

    fn fields(&self, fields: &[FieldTemplate]) -> Result<(), SpecError> {
        for field in fields {
            if field.key.is_empty() {
                return Err(self.invalid("field keys must not be empty"));
            }
            match (&field.value, &field.raw) {
                (Some(template), None) | (None, Some(template)) => self.template(template)?,
                _ => {
                    return Err(self.invalid(format!(
                        "field {} needs exactly one of value or raw",
                        field.key
                    )));
                }
            }
        }
        Ok(())
    }

    fn template(&self, template: &str) -> Result<(), SpecError> {
        resolve::validate_template(template)
            .map_err(|message| self.invalid(format!("template {template:?}: {message}")))
    }
}

fn is_single_name(value: &str) -> bool {
    let mut components = Path::new(value).components();
    matches!(
        (components.next(), components.next()),
        (Some(Component::Normal(_)), None)
    ) && !value.contains(['/', '\\'])
}

const HEADLESS_PLACEHOLDERS: [&str; 8] = [
    "model",
    "effort",
    "workspace",
    "home",
    "plugin",
    "skill",
    "budget_usd",
    "max_turns",
];
const HELPER_PLACEHOLDERS: [&str; 3] = ["model", "schema", "schema_file"];

impl HeadlessSpec {
    /// Validates what a trial would act on: linked auth files stay inside the configuration
    /// root, arguments name only placeholders the runner fills, login phrases can match, and
    /// isolated and passed-through variables are real names.
    pub fn validate(&self, id: &str) -> Result<(), SpecError> {
        let invalid = |message: String| SpecError::Invalid {
            id: id.to_owned(),
            message,
        };
        validate_auth(&self.auth).map_err(invalid)?;
        let arguments = [
            &self.args,
            &self.model_args,
            &self.effort_args,
            &self.workspace_args,
            &self.delivery_args,
            &self.budget_args,
            &self.turn_args,
            &self.sandbox,
            &self.subcommand,
        ];
        for argument in arguments.into_iter().flatten() {
            if let Some(name) =
                placeholders(argument).find(|name| !HEADLESS_PLACEHOLDERS.contains(name))
            {
                return Err(invalid(format!(
                    "headless argument {argument:?}: unknown placeholder {{{name}}}"
                )));
            }
        }
        if let Some(argument) = self
            .login_check_args
            .iter()
            .find(|argument| placeholders(argument).next().is_some())
        {
            return Err(invalid(format!(
                "headless login_check_args entry {argument:?} takes no placeholder"
            )));
        }
        for argument in &self.helper_args {
            if let Some(name) =
                placeholders(argument).find(|name| !HELPER_PLACEHOLDERS.contains(name))
            {
                return Err(invalid(format!(
                    "headless helper argument {argument:?}: unknown placeholder {{{name}}}"
                )));
            }
        }
        if !self.helper_args.is_empty()
            && !self.helper_args.iter().any(|argument| {
                placeholders(argument).any(|name| name == "schema" || name == "schema_file")
            })
        {
            return Err(invalid(
                "headless helper_args must pass {schema} or {schema_file}, or the answer has no shape"
                    .to_owned(),
            ));
        }
        self.validate_models().map_err(invalid)?;
        for (key, phrases) in [
            ("login_errors", &self.login_errors),
            ("model_errors", &self.model_errors),
            ("limit_errors", &self.limit_errors),
        ] {
            for phrase in phrases {
                if phrase.trim().is_empty()
                    || phrase.trim() != phrase
                    || phrase.to_lowercase() != *phrase
                {
                    return Err(invalid(format!(
                        "headless {key} entry {phrase:?} must be lowercase, trimmed and not empty"
                    )));
                }
            }
        }
        for name in self.isolate_env.keys() {
            if !is_variable_name(name) {
                return Err(invalid(format!(
                    "headless isolate_env {name:?} must be an environment variable name ([A-Z_][A-Z0-9_]*)"
                )));
            }
        }
        Ok(())
    }

    fn validate_models(&self) -> Result<(), String> {
        if let Some(level) = self
            .effort_levels
            .iter()
            .find(|level| domain::eval_suite::EvalEffort::new(level.as_str()).is_err())
        {
            return Err(format!(
                "headless effort_levels entry {level:?} must be one lowercase word"
            ));
        }
        let Some(catalog) = &self.model_catalog else {
            return Ok(());
        };
        if catalog.args.is_empty() {
            return Err(
                "headless model_catalog args must name the command that lists models".to_owned(),
            );
        }
        if let Some(argument) = catalog
            .args
            .iter()
            .find(|argument| placeholders(argument).next().is_some())
        {
            return Err(format!(
                "headless model_catalog argument {argument:?} takes no placeholder"
            ));
        }
        if catalog
            .stdin
            .as_deref()
            .is_some_and(|line| line.is_empty() || line.contains(['\n', '\r']))
        {
            return Err("headless model_catalog stdin must be one line, not empty".to_owned());
        }
        Ok(())
    }
}

fn validate_auth(auth: &HeadlessAuth) -> Result<(), String> {
    match auth {
        HeadlessAuth::Inherit {} => Ok(()),
        HeadlessAuth::LinkFile { files } => files.iter().try_for_each(|file| {
            validate_relative(file, false)
                .map_err(|error| format!("headless auth file {file:?}: {error}"))
        }),
        HeadlessAuth::EnvKey { vars } => vars.iter().find(|name| !is_variable_name(name)).map_or(
            Ok(()),
            |name| {
                Err(format!(
                    "headless auth variable {name:?} must be an environment variable name ([A-Z_][A-Z0-9_]*)"
                ))
            },
        ),
    }
}

fn is_variable_name(name: &str) -> bool {
    let mut characters = name.chars();
    characters
        .next()
        .is_some_and(|first| first.is_ascii_uppercase() || first == '_')
        && characters.all(|character| {
            character.is_ascii_uppercase() || character.is_ascii_digit() || character == '_'
        })
}

fn placeholders(argument: &str) -> impl Iterator<Item = &str> {
    argument.split('{').skip(1).filter_map(|rest| {
        let (name, _) = rest.split_once('}')?;
        resolve::is_placeholder_name(name).then_some(name)
    })
}

#[derive(Debug, thiserror::Error)]
enum PathRuleError {
    #[error("invalid environment variable name {0:?}")]
    EnvName(String),
    #[error("candidate {0:?} must be `~` or `~/<path>`")]
    HomeCandidate(String),
    #[error("candidate {0:?} must start with `~` or `$`")]
    CandidatePrefix(String),
    #[error("must be a non-empty relative path without backslashes")]
    EmptyOrBackslashed,
    #[error("must not be absolute")]
    Absolute,
    #[error("must not contain `..`, `.`, or empty segments")]
    NonNormalSegment,
}

fn validate_env_name(name: &str) -> Result<(), PathRuleError> {
    if !name.is_empty()
        && name
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '_')
    {
        Ok(())
    } else {
        Err(PathRuleError::EnvName(name.to_owned()))
    }
}

fn validate_root_candidate(candidate: &str) -> Result<(), PathRuleError> {
    let relative = if let Some(rest) = candidate.strip_prefix('~') {
        match rest.strip_prefix('/') {
            Some(relative) => relative,
            None if rest.is_empty() => rest,
            None => return Err(PathRuleError::HomeCandidate(candidate.to_owned())),
        }
    } else if let Some(variable) = candidate.strip_prefix('$') {
        let (name, relative) = variable.split_once('/').unwrap_or((variable, ""));
        validate_env_name(name)?;
        relative
    } else {
        return Err(PathRuleError::CandidatePrefix(candidate.to_owned()));
    };
    if relative.is_empty() {
        Ok(())
    } else {
        validate_relative(relative, false)
    }
}

/// Rejects empty, absolute, backslashed, `..`-bearing, or otherwise non-normal paths.
fn validate_relative(path: &str, allow_dot: bool) -> Result<(), PathRuleError> {
    if allow_dot && path == "." {
        return Ok(());
    }
    if path.is_empty() || path.contains('\0') || path.contains('\\') {
        return Err(PathRuleError::EmptyOrBackslashed);
    }
    let parsed = Path::new(path);
    if parsed.is_absolute() || path.starts_with('/') {
        return Err(PathRuleError::Absolute);
    }
    if parsed
        .components()
        .any(|component| !matches!(component, Component::Normal(_)))
        || path
            .split('/')
            .any(|segment| segment.is_empty() || segment == "." || segment == "..")
    {
        return Err(PathRuleError::NonNormalSegment);
    }
    Ok(())
}

fn names_a_harness(id: HarnessId) -> bool {
    id.is_built_in() || HarnessId::user_defined(id.wire_value()).is_ok()
}
