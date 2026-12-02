//! Copy for the questions adding a source asks, once, before it installs: which tools its
//! members want to run without asking (and whether to let them), and for each member whose
//! name a different Resource has, whether to keep the person's own or replace it with this one.
//! Also how the answers become the install's [`InstallChoices`].

use std::collections::BTreeSet;

use domain::resource::ResourceKind;
use domain::trust::visible_text;
use domain::upstream::UpstreamPath;
use engine::install_preview::{NotReplaceable, PermissionsAsk};
use engine::one_click::{
    ClashOptions, InstallChoices, InstallQuestions, MemberClash, NameAnswer, install_questions,
};
use engine::upstream::UpstreamInstallPreview;
use runtime::harness_catalog::display_name;

/// The dialog's Add button.
pub(crate) const ADD: &str = "Add";
/// The permissions section's heading, and its toggle for the whole list of tools.
pub(crate) const TOOL_ACCESS: &str = "Tool access";
pub(crate) const SHOW_ALL: &str = "Show all";
pub(crate) const SHOW_FEWER: &str = "Show fewer";
/// A name question's answers.
pub(crate) const KEEP_YOURS: &str = "Keep yours";
pub(crate) const REPLACE: &str = "Replace";
/// The notification when the person kept their own of every member and nothing else installs.
pub(crate) const NOTHING_ADDED: &str = "Nothing added: you kept your own";

/// How many tools the line names before "and N more".
const MAX_NAMED: usize = 3;

/// The dialog's title: "Add release-tools".
pub(crate) fn add_title(name: &str) -> String {
    format!("Add {}", visible_text(name))
}

/// The title of a dialog adding `count` plugins, the `first` named: "Add <name>" for one,
/// "Add 3 plugins" for a batch.
pub(crate) fn plugins_title(count: usize, first: Option<&str>) -> String {
    match (count, first) {
        (1, Some(one)) => add_title(one),
        _ => format!("Add {}", counted(count, "plugin", "plugins")),
    }
}

/// The line under the title, from the facts known: "acme/grepika · 1 plugin · 14 items".
pub(crate) fn add_subtitle(source: Option<&str>, plugins: usize, items: usize) -> String {
    let mut parts: Vec<String> = source.map(visible_text).into_iter().collect();
    if plugins > 0 {
        parts.push(counted(plugins, "plugin", "plugins"));
    }
    parts.push(counted(items, "item", "items"));
    parts.join(" · ")
}

/// What the person answered: whether the tools may run without asking, and the members they
/// chose Replace for. The default is the dialog as it opens: not allowed, Keep yours on every
/// name.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct InstallAnswers {
    pub(crate) allow_permissions: bool,
    pub(crate) replace: BTreeSet<Option<UpstreamPath>>,
}

impl InstallAnswers {
    /// The install's choices, with an answer for every name asked: Replace replaces the
    /// person's own where it can become the incoming one, and every other name keeps theirs.
    /// So the install leaves no name clash for anyone to answer later.
    pub(crate) fn choices(&self, questions: &InstallQuestions) -> InstallChoices {
        InstallChoices {
            allow_permissions: self.allow_permissions,
            names: questions
                .name_questions()
                .map(|clash| {
                    let answer = if clash.options == ClashOptions::KeepOrReplace
                        && self.replace.contains(&clash.upstream_path)
                    {
                        NameAnswer::Replace
                    } else {
                        NameAnswer::KeepYours
                    };
                    (clash.upstream_path.clone(), answer)
                })
                .collect(),
        }
    }
}

/// Whether adding asks anything: a permission, or a name that does not link.
pub(crate) fn asks_anything(questions: &InstallQuestions) -> bool {
    questions.asks_permissions() || questions.name_questions().next().is_some()
}

/// The kinds of the members of `preview` with permissions Kitling cannot read. A member that
/// cannot be installed asks nothing.
pub(crate) fn unreadable_kinds(preview: &UpstreamInstallPreview) -> Vec<ResourceKind> {
    preview
        .members
        .iter()
        .filter_map(|member| member.preview.as_ref().ok())
        .filter(|incoming| {
            incoming
                .decisions
                .iter()
                .filter_map(|decision| decision.permissions.as_ref())
                .any(|ask| matches!(ask, PermissionsAsk::Unreadable))
        })
        .map(|incoming| incoming.kind)
        .collect()
}

/// What the members ask to do without asking: the distinct tools, the other permission
/// fields, and the kinds of members whose permissions cannot be read. Untrusted text is made
/// visible here.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct ToolAccess {
    tools: Vec<String>,
    other: Vec<String>,
    unreadable: Vec<ResourceKind>,
}

impl ToolAccess {
    /// What `questions` ask, or `None` when they ask no permission. `unreadable` are the kinds
    /// of the members whose permissions cannot be read ([`unreadable_kinds`]).
    pub(crate) fn of(questions: &InstallQuestions, unreadable: Vec<ResourceKind>) -> Option<Self> {
        if !questions.asks_permissions() {
            return None;
        }
        let mut access = Self {
            unreadable,
            ..Self::default()
        };
        for asked in &questions.permissions {
            let permission = &asked.permission;
            let (list, shown) = if permission.is_tool_field() {
                (&mut access.tools, visible_text(&permission.value))
            } else {
                (
                    &mut access.other,
                    format!(
                        "{} {}",
                        visible_text(&permission.field),
                        visible_text(&permission.value)
                    ),
                )
            };
            if !list.contains(&shown) {
                list.push(shown);
            }
        }
        Some(access)
    }

    /// "10 grepika tools: search, refs, outline and 7 more", or "2 tools: Read and Grep".
    /// `None` when no tool is asked for.
    pub(crate) fn tools_line(&self) -> Option<String> {
        if self.tools.is_empty() {
            return None;
        }
        let (server, names) = self.short_names();
        let count = names.len();
        let noun = if count == 1 { "tool" } else { "tools" };
        let what = server.map_or_else(
            || format!("{count} {noun}"),
            |server| format!("{count} {server} {noun}"),
        );
        let shown = &names[..count.min(MAX_NAMED)];
        let mut parts: Vec<String> = shown.iter().map(|name| (*name).to_owned()).collect();
        if count > MAX_NAMED {
            parts.push(format!("{} more", count - MAX_NAMED));
        }
        Some(format!("{what}: {}", and_list(&parts)))
    }

    /// How many tools the line leaves out, which Show all lists.
    pub(crate) const fn hidden(&self) -> usize {
        self.tools.len().saturating_sub(MAX_NAMED)
    }

    /// Every tool, as the line names them: "search, refs and outline".
    pub(crate) fn all_tools(&self) -> String {
        let names: Vec<String> = self
            .short_names()
            .1
            .into_iter()
            .map(str::to_owned)
            .collect();
        and_list(&names)
    }

    /// The permissions that are not tools, in plain words: "Also asks for: model opus."
    pub(crate) fn other_line(&self) -> Option<String> {
        (!self.other.is_empty()).then(|| format!("Also asks for: {}.", self.other.join(", ")))
    }

    /// "A skill has permissions Kitling can't read.", or `None` when every one can be read.
    pub(crate) fn unreadable_line(&self) -> Option<String> {
        if self.unreadable.is_empty() {
            return None;
        }
        let verb = if self.unreadable.len() == 1 {
            "has"
        } else {
            "have"
        };
        Some(format!(
            "{} {verb} permissions Kitling can't read.",
            members(&self.unreadable)
        ))
    }

    /// The checkbox's label, which is also its accessible name.
    pub(crate) const fn allow_label(&self) -> &'static str {
        match (self.only_tools(), self.tools.len()) {
            (true, 1) => "Let it run without asking",
            (true, _) => "Let them run without asking",
            (false, _) => "Allow these permissions",
        }
    }

    /// What leaving the checkbox off means, under its label.
    pub(crate) const fn allow_help(&self) -> &'static str {
        if self.only_tools() {
            "Off: your AI tool asks before each one."
        } else {
            "Off: Kitling leaves them out of what it adds."
        }
    }

    /// Only tools are asked for, so off still lets them run, after asking.
    const fn only_tools(&self) -> bool {
        self.other.is_empty() && self.unreadable.is_empty()
    }

    /// The tools without the `mcp__<server>__` prefix when every one has the same, with that
    /// server's name; otherwise the tools as they are.
    fn short_names(&self) -> (Option<&str>, Vec<&str>) {
        let parts: Option<Vec<(&str, &str)>> =
            self.tools.iter().map(|tool| mcp_parts(tool)).collect();
        match parts {
            Some(parts)
                if parts
                    .first()
                    .is_some_and(|(first, _)| parts.iter().all(|(server, _)| server == first)) =>
            {
                let server = parts.first().map(|(server, _)| *server);
                (server, parts.into_iter().map(|(_, name)| name).collect())
            }
            _ => (None, self.tools.iter().map(String::as_str).collect()),
        }
    }
}

/// An MCP tool's server and own name: `mcp__grepika__search` is `grepika` and `search`.
fn mcp_parts(tool: &str) -> Option<(&str, &str)> {
    let (server, name) = tool.strip_prefix("mcp__")?.split_once("__")?;
    (!server.is_empty() && !name.is_empty()).then_some((server, name))
}

/// The names section's heading: "You already have skills with these names", or "a skill with
/// this name" for one.
pub(crate) fn names_heading(clashes: &[&MemberClash]) -> String {
    match clashes {
        [one] => format!("You already have {} with this name", with_article(one.kind)),
        _ => format!(
            "You already have {} with these names",
            plural_of(clashes.iter().map(|clash| clash.kind))
        ),
    }
}

/// The line under the names that says Replace can be undone, when any name can be replaced:
/// "Replace keeps your version in the skill's history, so you can go back."
pub(crate) fn replace_note(clashes: &[&MemberClash]) -> Option<String> {
    let mut kinds = clashes
        .iter()
        .filter(|clash| clash.options == ClashOptions::KeepOrReplace)
        .map(|clash| clash.kind)
        .peekable();
    let first = *kinds.peek()?;
    let whose = if kinds.all(|kind| kind == first) {
        format!("the {}'s", kind_words(first).0)
    } else {
        "its".to_owned()
    };
    Some(format!(
        "Replace keeps your version in {whose} history, so you can go back."
    ))
}

/// The answers a name offers: Keep yours and Replace, or only Keep yours when the person's own
/// cannot become the incoming one.
pub(crate) const fn name_options(clash: &MemberClash) -> &'static [&'static str] {
    match clash.options {
        ClashOptions::KeepOrReplace => &[KEEP_YOURS, REPLACE],
        ClashOptions::TakesOver | ClashOptions::KeepYoursOnly(_) => &[KEEP_YOURS],
    }
}

/// What a name whose Resource cannot become the incoming one says instead of asking, with the
/// reason in the person's words: "Keeping yours: you edited it in Codex". `None` for a name
/// that is asked or taken over.
pub(crate) fn keeping_yours(clash: &MemberClash) -> Option<String> {
    let ClashOptions::KeepYoursOnly(reason) = clash.options else {
        return None;
    };
    Some(match reason {
        NotReplaceable::EditedIn(harness) => {
            format!("Keeping yours: you edited it in {}", display_name(harness))
        }
        NotReplaceable::OutOfReach(harness) => format!(
            "Keeping yours: Kitling can't change your copy in {}",
            display_name(harness)
        ),
        NotReplaceable::Linked(harness) => format!(
            "Keeping yours: your copy in {} is a link to your own files",
            display_name(harness)
        ),
    })
}

/// One install the batch sheet asks about: a plugin, or the one source a single install adds.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct BatchSection {
    /// What it is called. Untrusted text.
    pub(crate) name: String,
    /// Where it comes from and how much it adds ([`add_subtitle`]).
    pub(crate) subtitle: String,
    /// What it asks, without the names asked once for the whole batch.
    pub(crate) questions: InstallQuestions,
    pub(crate) access: Option<ToolAccess>,
}

impl BatchSection {
    /// Whether it asks anything of its own.
    pub(crate) fn asks(&self) -> bool {
        asks_anything(&self.questions)
    }

    /// The names it asks that Replace can answer: what Keep all mine and Replace all set.
    pub(crate) fn replaceable(&self) -> impl Iterator<Item = &Option<UpstreamPath>> {
        self.questions
            .name_questions()
            .filter(|clash| clash.options == ClashOptions::KeepOrReplace)
            .map(|clash| &clash.upstream_path)
    }
}

/// One install of a batch that brings a name another install of the batch also brings.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SharedBringer {
    /// The install's section.
    pub(crate) section: usize,
    pub(crate) upstream_path: Option<UpstreamPath>,
    /// How it meets the person's own of that name, when they have one.
    pub(crate) clash: Option<ClashOptions>,
}

/// A name more than one install of the batch brings. Only one of them can have it, so it is
/// asked once, for the whole batch: the others leave it out.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SharedName {
    /// Untrusted text.
    pub(crate) name: String,
    pub(crate) kind: ResourceKind,
    pub(crate) bringers: Vec<SharedBringer>,
}

/// The answer to a name several installs bring: the person's own stays, or one install's
/// (by its place in [`SharedName::bringers`]) is added.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SharedAnswer {
    KeepYours,
    From(usize),
}

impl SharedName {
    /// Whether the person already has a Resource with this name.
    pub(crate) fn taken(&self) -> bool {
        self.bringers.iter().any(|bringer| bringer.clash.is_some())
    }

    /// The answers it offers: Keep yours when the person has one, then each install whose
    /// member can have the name (one that cannot replace the person's own is not offered).
    pub(crate) fn options(&self) -> Vec<SharedAnswer> {
        let mut options = Vec::new();
        if self.taken() {
            options.push(SharedAnswer::KeepYours);
        }
        options.extend(
            self.bringers
                .iter()
                .enumerate()
                .filter(|(_, bringer)| {
                    !matches!(bringer.clash, Some(ClashOptions::KeepYoursOnly(_)))
                })
                .map(|(index, _)| SharedAnswer::From(index)),
        );
        options
    }

    /// The answer the sheet opens with: an install that takes the person's own over without
    /// losing anything, else Keep yours when they have one, else the first install's.
    fn default_answer(&self) -> SharedAnswer {
        if let Some(index) = self
            .bringers
            .iter()
            .position(|bringer| bringer.clash == Some(ClashOptions::TakesOver))
        {
            return SharedAnswer::From(index);
        }
        if self.taken() {
            SharedAnswer::KeepYours
        } else {
            SharedAnswer::From(0)
        }
    }
}

/// Everything a batch of installs asks, once: each install's own questions, and the names more
/// than one of them brings.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct BatchQuestions {
    pub(crate) sections: Vec<BatchSection>,
    pub(crate) shared: Vec<SharedName>,
}

impl BatchQuestions {
    /// The questions of `installs` (each its name, subtitle and preview), in order. A name
    /// (of one kind) that two or more installs bring leaves their own questions and is asked
    /// once.
    pub(crate) fn new(installs: Vec<(String, String, &UpstreamInstallPreview)>) -> Self {
        let mut sections = Vec::with_capacity(installs.len());
        // Each name (of one kind) any install brings, in the order first brought.
        let mut brought: Vec<SharedName> = Vec::new();
        for (section, (name, subtitle, preview)) in installs.into_iter().enumerate() {
            let questions = install_questions(preview);
            for member in &preview.members {
                let Ok(incoming) = &member.preview else {
                    continue;
                };
                let clash = questions
                    .clashes
                    .iter()
                    .find(|clash| clash.upstream_path == member.upstream_path)
                    .map(|clash| clash.options);
                let bringer = SharedBringer {
                    section,
                    upstream_path: member.upstream_path.clone(),
                    clash,
                };
                match brought
                    .iter_mut()
                    .find(|known| known.kind == incoming.kind && known.name == incoming.name)
                {
                    Some(known) => known.bringers.push(bringer),
                    None => brought.push(SharedName {
                        name: incoming.name.clone(),
                        kind: incoming.kind,
                        bringers: vec![bringer],
                    }),
                }
            }
            let access = ToolAccess::of(&questions, unreadable_kinds(preview));
            sections.push(BatchSection {
                name,
                subtitle,
                questions,
                access,
            });
        }
        let shared: Vec<SharedName> = brought
            .into_iter()
            .filter(|name| {
                let mut sections = name.bringers.iter().map(|bringer| bringer.section);
                let first = sections.next();
                sections.any(|section| Some(section) != first)
            })
            .collect();
        for name in &shared {
            for bringer in &name.bringers {
                if let Some(section) = sections.get_mut(bringer.section) {
                    section
                        .questions
                        .clashes
                        .retain(|clash| clash.upstream_path != bringer.upstream_path);
                }
            }
        }
        Self { sections, shared }
    }

    /// Whether the batch asks anything at all.
    pub(crate) fn asks_anything(&self) -> bool {
        !self.shared.is_empty() || self.sections.iter().any(BatchSection::asks)
    }

    /// One install alone: the sheet is that install's own, as it always was.
    pub(crate) const fn single(&self) -> bool {
        self.sections.len() == 1 && self.shared.is_empty()
    }

    /// The sheet's title: "Add release-tools", or "Add 3 plugins".
    pub(crate) fn title(&self) -> String {
        plugins_title(
            self.sections.len(),
            self.sections.first().map(|section| section.name.as_str()),
        )
    }

    /// The line under a batch's title: "3 plugins · 2 have something to decide".
    pub(crate) fn batch_subtitle(&self) -> String {
        let deciding = self
            .sections
            .iter()
            .enumerate()
            .filter(|(index, section)| section.asks() || self.shares(*index))
            .count();
        let verb = if deciding == 1 { "has" } else { "have" };
        format!(
            "{} · {deciding} {verb} something to decide",
            counted(self.sections.len(), "plugin", "plugins")
        )
    }

    /// Whether the install at `section` brings a name another install also brings.
    fn shares(&self, section: usize) -> bool {
        self.shared.iter().any(|name| {
            name.bringers
                .iter()
                .any(|bringer| bringer.section == section)
        })
    }

    /// What an answer to `name` says: "Keep yours", or "From release-tools".
    pub(crate) fn option_label(&self, name: &SharedName, answer: SharedAnswer) -> String {
        match answer {
            SharedAnswer::KeepYours => KEEP_YOURS.to_owned(),
            SharedAnswer::From(index) => name
                .bringers
                .get(index)
                .and_then(|bringer| self.sections.get(bringer.section))
                .map_or_else(String::new, |section| {
                    format!("From {}", visible_text(&section.name))
                }),
        }
    }

    /// The names of the installs that ask nothing, not even about a name another install also
    /// brings, in order. Untrusted text.
    pub(crate) fn quiet(&self) -> Vec<&str> {
        self.sections
            .iter()
            .enumerate()
            .filter(|(index, section)| !section.asks() && !self.shares(*index))
            .map(|(_, section)| section.name.as_str())
            .collect()
    }
}

/// The heading over the names several installs bring: "More than one plugin brings these
/// names", or "this name" for one.
pub(crate) fn shared_heading(shared: &[SharedName]) -> String {
    match shared {
        [_] => "More than one plugin brings this name".to_owned(),
        _ => "More than one plugin brings these names".to_owned(),
    }
}

/// The line under the names several installs bring.
pub(crate) const SHARED_NOTE: &str = "Only one can add it; the others leave it out.";
/// A plugin's answers for every name it asks.
pub(crate) const KEEP_ALL_MINE: &str = "Keep all mine";
pub(crate) const REPLACE_ALL: &str = "Replace all";

/// The collapsed line for the installs that ask nothing: "2 more plugins ask nothing", or,
/// when none asks anything of its own, "2 plugins ask nothing else".
pub(crate) fn quiet_line(count: usize, others_ask: bool) -> String {
    let (noun, verb) = if count == 1 {
        ("plugin", "asks")
    } else {
        ("plugins", "ask")
    };
    if others_ask {
        format!("{count} more {noun} {verb} nothing")
    } else {
        format!("{count} {noun} {verb} nothing else")
    }
}

/// The names `quiet` lists when the collapsed line opens: "a, b and c".
pub(crate) fn quiet_names(quiet: &[&str]) -> String {
    and_list(
        &quiet
            .iter()
            .map(|name| visible_text(name))
            .collect::<Vec<_>>(),
    )
}

/// What the person answered across a batch: each install's own answers, and one answer for
/// each name several installs bring.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct BatchAnswers {
    pub(crate) sections: Vec<InstallAnswers>,
    pub(crate) shared: Vec<SharedAnswer>,
}

impl BatchAnswers {
    /// The answers as the sheet opens: nothing allowed, Keep yours on every name, and each
    /// shared name its [default](SharedName::default_answer).
    pub(crate) fn new(questions: &BatchQuestions) -> Self {
        Self {
            sections: vec![InstallAnswers::default(); questions.sections.len()],
            shared: questions
                .shared
                .iter()
                .map(SharedName::default_answer)
                .collect(),
        }
    }

    /// Keep all mine (`replace` false) or Replace all on the install at `section`.
    pub(crate) fn answer_all(&mut self, questions: &BatchQuestions, section: usize, replace: bool) {
        let (Some(answers), Some(asked)) = (
            self.sections.get_mut(section),
            questions.sections.get(section),
        ) else {
            return;
        };
        answers.replace = if replace {
            asked.replaceable().cloned().collect()
        } else {
            BTreeSet::new()
        };
    }

    /// Each install's choices, in order, with the members it leaves out because the person
    /// chose another install's (or their own) for a name several bring.
    pub(crate) fn choices(
        &self,
        questions: &BatchQuestions,
    ) -> Vec<(InstallChoices, BTreeSet<Option<UpstreamPath>>)> {
        let mut chosen: Vec<(InstallChoices, BTreeSet<Option<UpstreamPath>>)> = questions
            .sections
            .iter()
            .enumerate()
            .map(|(index, section)| {
                let answers = self.sections.get(index).cloned().unwrap_or_default();
                (answers.choices(&section.questions), BTreeSet::new())
            })
            .collect();
        for (name, answer) in questions.shared.iter().zip(&self.shared) {
            for (index, bringer) in name.bringers.iter().enumerate() {
                let Some((choices, left_out)) = chosen.get_mut(bringer.section) else {
                    continue;
                };
                if *answer == SharedAnswer::From(index) {
                    if bringer.clash == Some(ClashOptions::KeepOrReplace) {
                        choices
                            .names
                            .insert(bringer.upstream_path.clone(), NameAnswer::Replace);
                    }
                } else {
                    left_out.insert(bringer.upstream_path.clone());
                }
            }
        }
        chosen
    }
}

/// "1 item", "14 items".
fn counted(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

/// "skills" when every kind is a skill, "items" when they differ.
fn plural_of(mut kinds: impl Iterator<Item = ResourceKind>) -> &'static str {
    let Some(first) = kinds.next() else {
        return "items";
    };
    if kinds.all(|kind| kind == first) {
        kind_words(first).1
    } else {
        "items"
    }
}

/// "A skill", "3 skills", "2 items" when the kinds differ. Starts a sentence.
fn members(kinds: &[ResourceKind]) -> String {
    match kinds {
        [] => "Its members".to_owned(),
        [kind] => {
            let words = with_article(*kind);
            let mut chars = words.chars();
            chars.next().map_or_else(String::new, |first| {
                first.to_uppercase().collect::<String>() + chars.as_str()
            })
        }
        _ => format!("{} {}", kinds.len(), plural_of(kinds.iter().copied())),
    }
}

/// "a", "a and b", "a, b and c".
fn and_list(parts: &[String]) -> String {
    match parts {
        [] => String::new(),
        [one] => one.clone(),
        [init @ .., last] => format!("{} and {last}", init.join(", ")),
    }
}

/// "a skill", "an agent".
fn with_article(kind: ResourceKind) -> String {
    let noun = kind_words(kind).0;
    let article = if noun.starts_with(['a', 'e', 'i', 'o', 'u']) {
        "an"
    } else {
        "a"
    };
    format!("{article} {noun}")
}

pub(crate) const fn kind_words(kind: ResourceKind) -> (&'static str, &'static str) {
    match kind {
        ResourceKind::Skill => ("skill", "skills"),
        ResourceKind::Agent => ("agent", "agents"),
        ResourceKind::Command => ("command", "commands"),
        ResourceKind::Instruction => ("instruction", "instructions"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use domain::harness::HarnessId;
    use engine::install_preview::Permission;
    use engine::one_click::AskedPermission;

    fn path(value: &str) -> Option<UpstreamPath> {
        UpstreamPath::parse(value).ok()
    }

    fn asked(field: &str, value: &str) -> AskedPermission {
        AskedPermission {
            permission: Permission {
                field: field.into(),
                value: value.into(),
                entries: vec![value.into()],
            },
            members: 1,
        }
    }

    fn clash(name: &str, kind: ResourceKind, options: ClashOptions) -> MemberClash {
        MemberClash {
            upstream_path: path(name),
            name: name.into(),
            kind,
            options,
        }
    }

    fn access(permissions: Vec<AskedPermission>, unreadable: &[ResourceKind]) -> ToolAccess {
        let questions = InstallQuestions {
            unreadable_permissions: unreadable.len(),
            permissions,
            ..InstallQuestions::default()
        };
        ToolAccess::of(&questions, unreadable.to_vec())
            .unwrap_or_else(|| panic!("the questions ask for permissions"))
    }

    fn tools(names: &[&str]) -> Vec<AskedPermission> {
        names
            .iter()
            .map(|name| asked("allowed-tools", name))
            .collect()
    }

    /// Tools that all come from one MCP server are named by the server, without its prefix:
    /// the first three, then how many more, and Show all lists every one.
    #[test]
    fn tools_of_one_mcp_server_are_named_by_the_server() {
        let grepika = [
            "search",
            "refs",
            "outline",
            "context",
            "get",
            "toc",
            "stats",
            "index",
            "diff",
            "add_workspace",
        ]
        .map(|tool| format!("mcp__grepika__{tool}"));
        let access = access(
            tools(&grepika.iter().map(String::as_str).collect::<Vec<_>>()),
            &[],
        );
        assert_eq!(
            access.tools_line().as_deref(),
            Some("10 grepika tools: search, refs, outline and 7 more")
        );
        assert_eq!(access.hidden(), 7);
        assert_eq!(
            access.all_tools(),
            "search, refs, outline, context, get, toc, stats, index, diff and add_workspace"
        );
        assert_eq!(access.allow_label(), "Let them run without asking");
        assert_eq!(
            access.allow_help(),
            "Off: your AI tool asks before each one."
        );
    }

    /// Other tools keep their names; a few need no Show all.
    #[test]
    fn other_tools_are_named_as_they_are() {
        let few = access(
            tools(&["Bash(git push:*)", "Read", "mcp__grepika__search"]),
            &[],
        );
        assert_eq!(
            few.tools_line().as_deref(),
            Some("3 tools: Bash(git push:*), Read and mcp__grepika__search")
        );
        assert_eq!(few.hidden(), 0, "nothing to show all of");
        let one = access(tools(&["mcp__grepika__search"]), &[]);
        assert_eq!(one.tools_line().as_deref(), Some("1 grepika tool: search"));
        assert_eq!(one.allow_label(), "Let it run without asking");
        let many = access(tools(&["Read", "Grep", "Glob", "Edit", "Write"]), &[]);
        assert_eq!(
            many.tools_line().as_deref(),
            Some("5 tools: Read, Grep, Glob and 2 more")
        );
    }

    /// The same tool asked by several members or under both tool fields is one tool.
    #[test]
    fn a_tool_asked_twice_is_counted_once() {
        let access = access(
            vec![
                asked("allowed-tools", "Read"),
                asked("tools", "Read"),
                asked("allowed-tools", "Grep"),
            ],
            &[],
        );
        assert_eq!(
            access.tools_line().as_deref(),
            Some("2 tools: Read and Grep")
        );
    }

    /// Fields other than tools are said in plain words, permissions Kitling can't read are
    /// said too, and the checkbox then allows them all.
    #[test]
    fn other_and_unreadable_permissions_are_said() {
        let mixed = access(
            vec![asked("allowed-tools", "Read"), asked("model", "opus")],
            &[ResourceKind::Skill],
        );
        assert_eq!(mixed.tools_line().as_deref(), Some("1 tool: Read"));
        assert_eq!(
            mixed.other_line().as_deref(),
            Some("Also asks for: model opus.")
        );
        assert_eq!(
            mixed.unreadable_line().as_deref(),
            Some("A skill has permissions Kitling can't read.")
        );
        assert_eq!(mixed.allow_label(), "Allow these permissions");
        assert_eq!(
            mixed.allow_help(),
            "Off: Kitling leaves them out of what it adds."
        );
        let unreadable = access(Vec::new(), &[ResourceKind::Skill; 2]);
        assert_eq!(unreadable.tools_line(), None);
        assert_eq!(
            unreadable.unreadable_line().as_deref(),
            Some("2 skills have permissions Kitling can't read.")
        );
        assert!(
            ToolAccess::of(&InstallQuestions::default(), Vec::new()).is_none(),
            "nothing asks"
        );
    }

    /// The title and subtitle say what is added, with only the facts known.
    #[test]
    fn the_title_and_subtitle_say_what_is_added() {
        assert_eq!(add_title("grepika"), "Add grepika");
        assert_eq!(
            add_subtitle(Some("adamthewilliam/grepika"), 1, 14),
            "adamthewilliam/grepika · 1 plugin · 14 items"
        );
        assert_eq!(
            add_subtitle(Some("acme/skills"), 0, 1),
            "acme/skills · 1 item"
        );
        assert_eq!(add_subtitle(None, 0, 3), "3 items");
    }

    /// The names section says what is taken, and only a name that can be replaced is offered
    /// Replace, with the line saying Replace can be undone.
    #[test]
    fn the_names_section_offers_replace_only_where_it_can() {
        let study = clash("study", ResourceKind::Skill, ClashOptions::KeepOrReplace);
        let apply = clash(
            "apply-pattern",
            ResourceKind::Skill,
            ClashOptions::KeepOrReplace,
        );
        let reviewer = clash(
            "reviewer",
            ResourceKind::Agent,
            ClashOptions::KeepYoursOnly(NotReplaceable::EditedIn(HarnessId::Codex)),
        );
        assert_eq!(
            names_heading(&[&study, &apply]),
            "You already have skills with these names"
        );
        assert_eq!(
            names_heading(&[&study]),
            "You already have a skill with this name"
        );
        assert_eq!(
            names_heading(&[&study, &reviewer]),
            "You already have items with these names"
        );
        assert_eq!(
            replace_note(&[&study, &reviewer]).as_deref(),
            Some("Replace keeps your version in the skill's history, so you can go back.")
        );
        assert_eq!(replace_note(&[&reviewer]), None, "nothing can be replaced");
        assert_eq!(name_options(&study), [KEEP_YOURS, REPLACE].as_slice());
        assert_eq!(name_options(&reviewer), [KEEP_YOURS].as_slice());
        assert_eq!(
            keeping_yours(&study),
            None,
            "a name that can be replaced is asked"
        );
        assert_eq!(
            keeping_yours(&reviewer).as_deref(),
            Some("Keeping yours: you edited it in Codex")
        );
    }

    /// A name that keeps yours always says why, naming the harness whose copy is in the way.
    #[test]
    fn keeping_yours_says_why() {
        let edited = clash(
            "refs",
            ResourceKind::Command,
            ClashOptions::KeepYoursOnly(NotReplaceable::EditedIn(HarnessId::OpenCode)),
        );
        let unreachable = clash(
            "refs",
            ResourceKind::Command,
            ClashOptions::KeepYoursOnly(NotReplaceable::OutOfReach(HarnessId::Cursor)),
        );
        assert_eq!(
            keeping_yours(&edited).as_deref(),
            Some("Keeping yours: you edited it in OpenCode")
        );
        assert_eq!(
            keeping_yours(&unreachable).as_deref(),
            Some("Keeping yours: Kitling can't change your copy in Cursor")
        );
    }

    /// Keep yours is the default for every name question and Replace answers Replace, so every
    /// name asked is answered and none is left to a clash. A name whose Resource cannot become
    /// the incoming one keeps yours whatever was picked, and a name that links is never asked,
    /// so never answered.
    #[test]
    fn answers_map_to_install_choices() {
        let questions = InstallQuestions {
            clashes: vec![
                clash("notes", ResourceKind::Skill, ClashOptions::KeepOrReplace),
                clash("review", ResourceKind::Skill, ClashOptions::KeepOrReplace),
                clash("lint", ResourceKind::Skill, ClashOptions::TakesOver),
                clash(
                    "reviewer",
                    ResourceKind::Agent,
                    ClashOptions::KeepYoursOnly(NotReplaceable::EditedIn(HarnessId::Codex)),
                ),
            ],
            ..InstallQuestions::default()
        };
        assert!(asks_anything(&questions));
        assert_eq!(
            InstallAnswers::default().choices(&questions),
            InstallChoices {
                allow_permissions: false,
                names: [
                    (path("notes"), NameAnswer::KeepYours),
                    (path("review"), NameAnswer::KeepYours),
                    (path("reviewer"), NameAnswer::KeepYours),
                ]
                .into_iter()
                .collect(),
            }
        );
        let answers = InstallAnswers {
            allow_permissions: true,
            replace: [path("review"), path("reviewer")].into_iter().collect(),
        };
        assert_eq!(
            answers.choices(&questions),
            InstallChoices {
                allow_permissions: true,
                names: [
                    (path("notes"), NameAnswer::KeepYours),
                    (path("review"), NameAnswer::Replace),
                    (path("reviewer"), NameAnswer::KeepYours),
                ]
                .into_iter()
                .collect(),
            }
        );
        let linking = InstallQuestions {
            clashes: vec![clash("lint", ResourceKind::Skill, ClashOptions::TakesOver)],
            ..InstallQuestions::default()
        };
        assert!(!asks_anything(&linking), "a name that links asks nothing");
    }
}
