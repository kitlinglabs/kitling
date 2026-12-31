//! Presentation recipes for Resources and their detail views.

use crate::features::resource_components::kind_label;
use crate::presenters::{capitalised, join_names};
use crate::routes::resources::resource_route::turn_off::Switch;
use desktop_app::resource_edit_session::ResourceEditStatus;
use desktop_app::resource_edit_session::drafts::DraftPersistence;
use desktop_ui::primitives::status::announce;
use gpui::{App, Entity, Role, SharedString, div, prelude::*, px, rems};
use gpui_component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, StyledExt as _,
    spinner::Spinner,
    text::{TextView, TextViewState, TextViewStyle},
    tooltip::Tooltip,
};

const DETAIL_CONTENT_PREVIEW_BYTES: usize = 64 * 1024;
use domain::{installation::InstallationStatus, resource::SourceStatus};

/// Emphasis markers that authors put in front of text meant for the model.
const MODEL_EMPHASIS_MARKERS: [&str; 3] = ["critical:", "important:", "note:"];
/// Openings that tell the model when to load a Resource rather than what it does.
const MODEL_TRIGGER_LEAD_INS: [&str; 6] = [
    "this skill should be used when the user asks to ",
    "this skill should be used when the user wants to ",
    "this skill should be used when ",
    "use when ",
    "use for ",
    "use to ",
];
/// Openings that name the kind of Resource, and what may follow them. "When…" is kept unless
/// what it asks for is itself what the Resource does ("when you need to review code").
const MODEL_KIND_LEAD_INS: [&str; 3] = ["use this skill ", "use this agent ", "use this command "];
const MODEL_NEED_LEAD_INS: [&str; 5] = [
    "when you need to ",
    "when you need ",
    "when you want to ",
    "to ",
    "for ",
];
/// Later sentences that only restate triggers or keyword lists for the model.
const MODEL_TRIGGER_SENTENCES: [&str; 10] = [
    "use when",
    "use only when",
    "use this skill",
    "use this agent",
    "use this command",
    "use whenever",
    "load when",
    "activate when",
    "triggers:",
    "keywords:",
];

/// A one-line, human-first summary for list rows and cards. Descriptions are written for the
/// model that loads the Resource, so model-only openings and trailing trigger sentences are
/// dropped for display; the stored description is unchanged.
pub(crate) fn resource_description_summary(description: &str) -> String {
    let collapsed = description.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut summary = collapsed.as_str();
    for marker in MODEL_EMPHASIS_MARKERS {
        summary = strip_prefix_ignore_case(summary, marker).map_or(summary, str::trim_start);
    }
    let led_in = MODEL_TRIGGER_LEAD_INS
        .iter()
        .find_map(|lead_in| strip_prefix_ignore_case(summary, lead_in))
        .or_else(|| after_kind_lead_in(summary));
    summary = led_in.unwrap_or(summary);
    // A list of the words a person might say reads as a list without its quotation marks.
    let unquoted;
    if led_in.is_some() && summary.starts_with('"') {
        unquoted = summary.replace('"', "");
        summary = &unquoted;
    }
    let lowercase = summary.to_ascii_lowercase();
    let end = MODEL_TRIGGER_SENTENCES
        .iter()
        .filter_map(|opening| lowercase.find(&format!(". {opening}")))
        .min()
        .map_or(summary.len(), |index| index + 1);
    let summary = summary[..end].trim();
    let summary = match summary.strip_suffix("..") {
        Some(sentence) if !sentence.ends_with('.') => &summary[..=sentence.len()],
        _ => summary,
    };
    if summary.is_empty() || (led_in.is_none() && summary.len() == collapsed.len()) {
        return collapsed;
    }
    capitalised(summary)
}

fn after_kind_lead_in(summary: &str) -> Option<&str> {
    let rest = MODEL_KIND_LEAD_INS
        .iter()
        .find_map(|lead_in| strip_prefix_ignore_case(summary, lead_in))?;
    MODEL_NEED_LEAD_INS
        .iter()
        .find_map(|lead_in| strip_prefix_ignore_case(rest, lead_in))
        .or_else(|| strip_prefix_ignore_case(rest, "when").map(|_| rest))
}

fn strip_prefix_ignore_case<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    text.get(..prefix.len())
        .filter(|head| head.eq_ignore_ascii_case(prefix))
        .map(|_| &text[prefix.len()..])
}

pub(crate) const fn resource_model_invocation_description() -> &'static str {
    "Allows compatible AI harnesses to load this Resource automatically when a task matches."
}

/// Resource detail and row menu labels for revealing/opening files and copying invocation commands.
pub(crate) const SHOW_IN_FINDER: &str = "Show in Finder";
pub(crate) const COPY_INVOCATION: &str = "Copy invocation";

/// The local file path on disk for `detail`: prefers a delivered harness copy (whose edits flow
/// back into Kitling automatically), then a present native source, then the Library's canonical
/// entrypoint or folder when `data_root` is open.
pub(crate) fn resource_local_path(
    detail: &engine::read_models::ResourceDetail,
    data_root: Option<&std::path::Path>,
) -> Option<std::path::PathBuf> {
    if let Some(receipt) = detail.installation_receipts.iter().find(|receipt| {
        !matches!(
            receipt.status,
            InstallationStatus::Missing | InstallationStatus::NotInstalled
        )
    }) {
        if !receipt.absolute_path.is_empty() {
            return Some(std::path::PathBuf::from(&receipt.absolute_path));
        }
        if !receipt.artifact_root.is_empty() {
            return Some(std::path::PathBuf::from(&receipt.artifact_root));
        }
    }
    if let Some(source) =
        detail.resource.sources.iter().find(|source| {
            source.status != SourceStatus::Missing && !source.logical_path.is_empty()
        })
    {
        return Some(std::path::PathBuf::from(&source.logical_path));
    }
    let root = data_root?;
    let canonical = root
        .join("resources")
        .join(detail.resource.id.as_str())
        .join("canonical");
    if detail.resource.entrypoint_path.is_empty() {
        Some(canonical)
    } else {
        Some(canonical.join(&detail.resource.entrypoint_path))
    }
}

/// The local directory on disk for a resource row when no detail is loaded yet: prefers the
/// row's origin folder when present, else the Library's canonical folder.
pub(crate) fn resource_row_local_path(
    resource_id: &str,
    origin_summary: Option<&str>,
    data_root: Option<&std::path::Path>,
) -> Option<std::path::PathBuf> {
    if let Some(origin) = origin_summary.filter(|origin| !origin.is_empty()) {
        return Some(std::path::PathBuf::from(origin));
    }
    data_root.map(|root| root.join("resources").join(resource_id).join("canonical"))
}

/// Where one copy of a Resource is installed, as the inspector's facts strip shows it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct InstallationFact {
    pub(crate) harness: domain::harness::HarnessId,
    /// "All projects" for a user-wide copy, otherwise the project's label.
    pub(crate) place: String,
    /// The installed path, with the home folder shortened to `~`.
    pub(crate) path: String,
    /// Set only when the copy needs attention; an in-sync copy says nothing.
    pub(crate) status: Option<&'static str>,
    /// The Target of Kitling's copy; `None` for an adopted native copy.
    pub(crate) target_id: Option<String>,
}

/// `absolute_path` with the home folder `home` shortened to `~`.
pub(crate) fn home_shortened(absolute_path: &str, home: Option<&str>) -> String {
    home.filter(|home| !home.is_empty())
        .and_then(|home| absolute_path.strip_prefix(home))
        .filter(|rest| rest.is_empty() || rest.starts_with('/'))
        .map_or_else(|| absolute_path.to_owned(), |rest| format!("~{rest}"))
}

/// The home folder paths are shortened against: the one the harnesses are read from, so an
/// overridden harness home (the verify sandbox) shortens every pane alike, else `$HOME`.
pub(crate) fn display_home(cx: &App) -> Option<String> {
    cx.try_global::<desktop_app::supervisor::ApplicationSupervisor>()
        .and_then(|supervisor| supervisor.handle().harness_home())
        .map(|home| home.to_string_lossy().into_owned())
        .or_else(|| std::env::var("HOME").ok())
}

pub(crate) fn installation_fact(
    harness: domain::harness::HarnessId,
    scope: domain::resource::Scope,
    target_label: &str,
    absolute_path: &str,
    status: Option<&'static str>,
    home: Option<&str>,
) -> InstallationFact {
    let path = home_shortened(absolute_path, home);
    InstallationFact {
        harness,
        place: match scope {
            domain::resource::Scope::User => "All projects".to_owned(),
            domain::resource::Scope::Project => target_label.to_owned(),
        },
        path,
        status,
        target_id: None,
    }
}

/// The harness whose copy `receipt` reads through its own Project folder, if it does.
fn folder_owner(
    detail: &engine::read_models::ResourceDetail,
    receipt: &domain::installation::InstallationReceipt,
) -> Option<domain::harness::HarnessId> {
    let link = receipt
        .linked_alias
        .as_ref()
        .filter(|link| link.through_folder)?;
    detail
        .installation_receipts
        .iter()
        .find(|owner| owner.id == link.owner_receipt_id)
        .map(|owner| owner.harness)
}

/// Every installed copy of the Resource, grouped by harness in display order: the copies
/// Kitling installed plus the present copies adopted from harness folders. A source that is the
/// same copy as a receipt is shown once, as the receipt.
pub(crate) fn installation_facts(
    detail: &engine::read_models::ResourceDetail,
    home: Option<&str>,
) -> Vec<InstallationFact> {
    let receipts = detail.installation_receipts.iter().map(|receipt| {
        // Kitling no longer updates a copy whose harness loads the Resource from a plugin; its
        // own line says so, so the copy asks for no attention here unless the user edited it.
        let status = if detail.copy_superseded_by_plugin(receipt) {
            None
        } else {
            harness_resource_status_label(None, Some(receipt.status))
        };
        let mut fact = InstallationFact {
            target_id: Some(receipt.target_id.to_string()),
            ..installation_fact(
                receipt.harness,
                receipt.scope,
                &receipt.target_label,
                &receipt.absolute_path,
                status,
                home,
            )
        };
        // A Target whose Project folder is a link to another harness's gets that harness's
        // copy: its place says so ("Claude Code in Shared, reads Codex's folder").
        if let Some(owner) = folder_owner(detail, receipt) {
            fact.place = format!(
                "{}, {}",
                fact.place,
                crate::routes::discover::install::install_sheet_view::reads_folder_text(owner)
            );
        }
        fact
    });
    // A skill source points at its folder or its SKILL.md; a receipt records both.
    let sources = detail
        .resource
        .sources
        .iter()
        .filter(|source| source.status != SourceStatus::Missing)
        .filter(|source| {
            !detail.installation_receipts.iter().any(|receipt| {
                receipt.harness == source.harness
                    && [&source.real_path, &source.logical_path]
                        .iter()
                        .any(|path| {
                            **path == receipt.artifact_root || **path == receipt.absolute_path
                        })
            })
        })
        .map(|source| {
            let project = detail
                .projects
                .iter()
                .find(|project| source.project_id.as_deref() == Some(project.id.as_str()))
                .map_or("Project", |project| project.name.as_str());
            installation_fact(
                source.harness,
                source.scope,
                project,
                &source.logical_path,
                harness_resource_status_label(Some(source.status), None),
                home,
            )
        });
    let mut facts = receipts.chain(sources).collect::<Vec<_>>();
    facts.sort_by(|left, right| {
        runtime::harness_catalog::display_name(left.harness)
            .cmp(runtime::harness_catalog::display_name(right.harness))
            .then_with(|| left.place.cmp(&right.place))
    });
    facts
}

/// The AI harnesses the Resource is currently available in: delivered copies, harnesses that
/// load a delivered copy from another harness's Skills folder, present native sources, and
/// enabled harness plugins, deduplicated and sorted by display name.
pub(crate) fn available_harnesses(
    detail: &engine::read_models::ResourceDetail,
) -> Vec<domain::harness::HarnessId> {
    let mut harnesses = Vec::new();
    for receipt in &detail.installation_receipts {
        if !matches!(
            receipt.status,
            InstallationStatus::Missing | InstallationStatus::NotInstalled
        ) {
            harnesses.push(receipt.harness);
        }
    }
    for source in &detail.resource.sources {
        if source.status != SourceStatus::Missing {
            harnesses.push(source.harness);
        }
    }
    for linked in &detail.linked_target_ids {
        if let Some(target) = detail
            .targets
            .iter()
            .find(|target| target.id.as_str() == linked.as_str())
        {
            harnesses.push(target.harness);
        }
    }
    for provided in &detail.plugin_provided {
        if let Some(target) = detail
            .targets
            .iter()
            .find(|target| target.id.as_str() == provided.target_id.as_str())
        {
            harnesses.push(target.harness);
        }
    }
    harnesses.extend(super::run_with::reader_harnesses(detail));
    harnesses.sort_by_key(|harness| {
        (
            runtime::harness_catalog::display_name(*harness),
            harness.wire_value(),
        )
    });
    harnesses.dedup();
    harnesses
}

/// One file on disk that holds a copy of the Resource, with every AI harness that reads it. Several
/// tools share one file when they read each other's folders (Cursor reads `~/.claude`), so a
/// copy that needs attention is named once, with every tool that reads it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ResourceLocation {
    /// The installed path, with the home folder shortened to `~`; a skill names its folder.
    pub(crate) path: String,
    /// "All projects" for a user-wide copy, otherwise the project's label.
    pub(crate) place: String,
    /// The tools that read this file, in display order.
    pub(crate) harnesses: Vec<domain::harness::HarnessId>,
    /// The first attention status any tool reports for this file.
    pub(crate) status: Option<&'static str>,
    /// A copy an AI harness ships and manages itself (Codex's `skills/.system`).
    pub(crate) built_in: bool,
}

/// The installation facts regrouped by file, in first-seen order of the display-sorted facts.
fn resource_locations(facts: &[InstallationFact]) -> Vec<ResourceLocation> {
    let mut locations: Vec<ResourceLocation> = Vec::new();
    for fact in facts {
        // A skill source may name its folder or its SKILL.md; both are the one skill.
        let path = fact.path.strip_suffix("/SKILL.md").unwrap_or(&fact.path);
        if let Some(location) = locations
            .iter_mut()
            .find(|location| location.path == path && location.place == fact.place)
        {
            if !location.harnesses.contains(&fact.harness) {
                location.harnesses.push(fact.harness);
            }
            location.status = location.status.or(fact.status);
            continue;
        }
        locations.push(ResourceLocation {
            path: path.to_owned(),
            place: fact.place.clone(),
            harnesses: vec![fact.harness],
            status: fact.status,
            built_in: path.contains("/.system/"),
        });
    }
    locations
}

/// The files that need attention and that no line already names, one line each: an edited
/// copy at a user Target is named on its taken copy line (`taken_targets`, the Targets those
/// lines name), and the exception line names the copies its own state describes in its harness.
pub(crate) fn attention_locations(
    facts: &[InstallationFact],
    taken_targets: &[String],
    exception: Option<&DeliveryException>,
) -> Vec<ResourceLocation> {
    let named = |fact: &InstallationFact| {
        let on_taken_line = fact
            .target_id
            .as_deref()
            .is_some_and(|target_id| taken_targets.iter().any(|taken| taken == target_id));
        on_taken_line || exception.is_some_and(|exception| exception_names(exception, fact))
    };
    resource_locations(facts)
        .into_iter()
        .filter(|location| location.status.is_some())
        .filter(|location| {
            facts
                .iter()
                .filter(|fact| {
                    fact.status.is_some()
                        && fact.place == location.place
                        && fact.path.strip_suffix("/SKILL.md").unwrap_or(&fact.path)
                            == location.path
                })
                .any(|fact| !named(fact))
        })
        .collect()
}

/// The files an AI harness ships and manages itself (Codex's `skills/.system`).
pub(crate) fn built_in_locations(facts: &[InstallationFact]) -> Vec<ResourceLocation> {
    resource_locations(facts)
        .into_iter()
        .filter(|location| location.built_in)
        .collect()
}

/// The tools that read `location`, as one name list: "Claude Code, Cursor".
fn location_tools(location: &ResourceLocation) -> String {
    location
        .harnesses
        .iter()
        .map(|harness| runtime::harness_catalog::display_name(*harness))
        .collect::<Vec<_>>()
        .join(", ")
}

/// "Codex: Missing", or "Codex in kitling: Missing" for a Project's copy: a file that needs
/// attention, by the tools that read it.
pub(crate) fn attention_text(location: &ResourceLocation) -> String {
    let status = location.status.unwrap_or_default();
    let tools = location_tools(location);
    if location.place == "All projects" {
        format!("{tools}: {status}")
    } else {
        format!("{tools} in {}: {status}", location.place)
    }
}

/// "Codex ships its own copy; edits there may be replaced": a built-in copy.
pub(crate) fn built_in_text(location: &ResourceLocation) -> String {
    format!(
        "{} ships its own copy; edits there may be replaced",
        location_tools(location)
    )
}

/// Whether the exception line describes `fact`: a copy in its harness in the state it names.
fn exception_names(exception: &DeliveryException, fact: &InstallationFact) -> bool {
    let (harness, expected_status) = match exception {
        DeliveryException::Outdated(harness) => (
            *harness,
            installation_status_label(InstallationStatus::Outdated),
        ),
        DeliveryException::Blocked(harness) => (
            *harness,
            installation_status_label(InstallationStatus::Blocked),
        ),
        DeliveryException::ChangedOutside { .. } => return false,
    };
    fact.harness == harness && fact.status == Some(expected_status)
}

pub(crate) const fn installation_status_label(status: InstallationStatus) -> &'static str {
    match status {
        InstallationStatus::InSync => "Available",
        InstallationStatus::Outdated => "Update available",
        InstallationStatus::Modified => "Changed in AI harness",
        InstallationStatus::Missing => "Missing",
        InstallationStatus::Blocked => "Needs review",
        InstallationStatus::NotInstalled => "Not added",
    }
}

pub(crate) const fn harness_resource_status_label(
    source_status: Option<SourceStatus>,
    installation_status: Option<InstallationStatus>,
) -> Option<&'static str> {
    match installation_status {
        Some(InstallationStatus::InSync) => None,
        Some(status) => Some(installation_status_label(status)),
        None => match source_status {
            Some(SourceStatus::InSync) | None => None,
            Some(SourceStatus::Missing) => Some("Missing"),
        },
    }
}

/// The one line the inspector shows when an active Harness did not get the current version as it
/// is. A normal, delivered save shows none. An edited copy is not one: it is a taken copy line.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum DeliveryException {
    /// The Harness already has an older copy on disk and does not have the current version yet.
    Outdated(domain::harness::HarnessId),
    /// Delivery to the Harness is blocked and needs review.
    Blocked(domain::harness::HarnessId),
    /// The current version was adopted from an edit made outside Kitling, in this Harness's
    /// folder when it is known, `when` ago.
    ChangedOutside {
        harness: Option<domain::harness::HarnessId>,
        when: Option<String>,
    },
}

/// The exception for `detail`, if any. `head_origin` is where the current version came from,
/// whether it is the Resource's first version, and how long ago it was made. Copies that are
/// behind come first, then an adopted outside edit. A first version came into Kitling, so it is
/// never an outside change, whatever its origin.
pub(crate) fn delivery_exception(
    detail: &engine::read_models::ResourceDetail,
    head_origin: Option<(&domain::revision::RevisionOrigin, bool, Option<String>)>,
) -> Option<DeliveryException> {
    // A copy whose harness loads the Resource from a plugin is not Kitling's to keep current.
    if let Some(receipt) = detail.installation_receipts.iter().find(|receipt| {
        !detail.copy_superseded_by_plugin(receipt)
            && matches!(
                receipt.status,
                InstallationStatus::Outdated | InstallationStatus::Blocked
            )
    }) {
        return Some(match receipt.status {
            InstallationStatus::Outdated => DeliveryException::Outdated(receipt.harness),
            _ => DeliveryException::Blocked(receipt.harness),
        });
    }
    let (domain::revision::RevisionOrigin::AdoptedFromSource { path }, false, when) = head_origin?
    else {
        return None;
    };
    Some(DeliveryException::ChangedOutside {
        harness: lone_harness_reading(&detail.resource.sources, path),
        when,
    })
}

/// The one Harness that reads the folder `path` sits in, among the present `sources`. `None`
/// when no Harness or more than one reads it (a shared folder such as `~/.agents/skills`), so
/// no Harness is named arbitrarily.
///
/// `path` is portable (`~/…`, relative to a Project root, or just the bundle name) and matches
/// a source whose machine path ends with it. A revision written before origins were portable
/// holds an absolute path, which matches only that exact path.
pub(crate) fn lone_harness_reading(
    sources: &[domain::resource::NativeSourceRef],
    path: &str,
) -> Option<domain::harness::HarnessId> {
    // An adopted skill names its folder or its SKILL.md; either sits in the source's folder.
    let folder = |path: &str| path.strip_suffix("/SKILL.md").unwrap_or(path).to_owned();
    let path = folder(path);
    let path = std::path::Path::new(path.strip_prefix("~/").unwrap_or(&path));
    if path.as_os_str().is_empty() || matches!(path.to_str(), Some("~" | ".")) {
        return None;
    }
    let mut harnesses = sources
        .iter()
        .filter(|source| source.status != SourceStatus::Missing)
        .filter(|source| {
            [&source.logical_path, &source.real_path]
                .iter()
                .any(|source_path| std::path::Path::new(&folder(source_path)).ends_with(path))
        })
        .map(|source| source.harness);
    let harness = harnesses.next()?;
    harnesses.all(|other| other == harness).then_some(harness)
}

/// The exception's text and the label of the action beside it, if it has one.
pub(crate) fn delivery_exception_copy(
    exception: &DeliveryException,
) -> (String, Option<&'static str>) {
    let name = |harness| runtime::harness_catalog::display_name(harness);
    match exception {
        DeliveryException::Outdated(harness) => (
            format!("Latest version not in {} yet", name(*harness)),
            None,
        ),
        DeliveryException::Blocked(harness) => {
            (format!("Needs review in {}", name(*harness)), None)
        }
        DeliveryException::ChangedOutside { harness, when } => {
            let place = harness.map_or_else(
                || "Changed outside Kitling".to_owned(),
                |harness| format!("Changed in {}", name(harness)),
            );
            let text = when
                .as_ref()
                .map_or_else(|| place.clone(), |when| format!("{place} {when}"));
            (text, Some("View change"))
        }
    }
}

/// What the user chose for a taken instruction file.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TakenFileChoice {
    /// Write Kitling's version there (Replace); what was there stays in the Library.
    Replace,
    /// Leave the file as it is and stop sending this Instruction there (Keep).
    Keep,
}

/// "Claude Code already has a CLAUDE.md": one line for each Target whose global instruction
/// file holds content Kitling did not write for this Instruction, in the detail's order.
pub(crate) fn taken_file_lines(detail: &engine::read_models::ResourceDetail) -> Vec<String> {
    detail
        .taken_instruction_files
        .iter()
        .map(|taken| {
            // Lines stay in the detail's order, so a line's position names its Target.
            let harness = detail
                .targets
                .iter()
                .find(|target| target.id.as_str() == taken.target_id)
                .map_or("An AI harness", |target| {
                    runtime::harness_catalog::display_name(target.harness)
                });
            let file_name = domain::trust::visible_text(&taken.file_name);
            let article = if file_name.starts_with(['A', 'E', 'I', 'O', 'U']) {
                "an"
            } else {
                "a"
            };
            format!("{harness} already has {article} {file_name}")
        })
        .collect()
}

/// "Codex is using AGENTS.override.md instead": one line for each Target whose Harness reads its
/// override file instead of the instruction file this Instruction is delivered to,
/// in the detail's order.
pub(crate) fn override_file_lines(detail: &engine::read_models::ResourceDetail) -> Vec<String> {
    detail
        .instruction_overrides
        .iter()
        .map(|shadowed| {
            let harness = detail
                .targets
                .iter()
                .find(|target| target.id.as_str() == shadowed.target_id)
                .map_or("An AI harness", |target| {
                    runtime::harness_catalog::display_name(target.harness)
                });
            let file_name = domain::trust::visible_text(&shadowed.file_name);
            format!("{harness} is using {file_name} instead")
        })
        .collect()
}

/// The mutation the `index`th taken file line's `choice` submits, if that line is still there.
pub(crate) fn taken_file_mutation(
    detail: &engine::read_models::ResourceDetail,
    index: usize,
    choice: TakenFileChoice,
) -> Option<engine::mutations::LibraryMutation> {
    let taken = detail.taken_instruction_files.get(index)?;
    let resource_id = detail.resource.id.clone();
    let target_id = taken.target_id.clone();
    Some(match choice {
        TakenFileChoice::Replace => engine::mutations::LibraryMutation::ReplaceInstructionFile {
            resource_id,
            target_id,
        },
        TakenFileChoice::Keep => engine::mutations::LibraryMutation::ExcludeTarget {
            resource_id,
            target_id,
        },
    })
}

/// The action that leaves another Resource's copy as it is and stops sending this one there.
pub(crate) const KEEP_THEIRS: &str = "Keep theirs";
pub(crate) const KEEP_MINE: &str = "Keep mine";
pub(crate) const USE_LIBRARY_VERSION: &str = "Use Library version";
pub(crate) const KEEP_BOTH: &str = "Keep both";
pub(crate) const MOVE_TO_TRASH: &str = "Move to Trash";
pub(crate) const REMOVE_LINK: &str = "Remove link";
pub(crate) const REPLACE_LINK: &str = "Replace link with Kitling's copy";
/// The action that opens the other Resource whose copy already uses this one's name.
pub(crate) const OPEN_OTHER_RESOURCE: &str = "Open";
/// The action that opens the untrusted Project whose copy was edited, where it is trusted.
pub(crate) const REVIEW_PROJECT: &str = "Review project";
/// The action that shows an unreadable copy in Finder.
pub(crate) const SHOW_COPY_IN_FINDER: &str = "Show in Finder";
/// Permissions row text when declined permissions were stripped cleanly.
pub(crate) const ASKS_BEFORE_RUNNING: &str = "Asks before running tools";
/// Permissions row text when declined permissions cannot be read or left out, so nothing is sent.
pub(crate) const PERMISSIONS_UNREADABLE: &str =
    "Tool permissions can't be read, so not sent until allowed";

/// What the Permissions row shows while the Resource has declined permissions.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PermissionsFact {
    /// Declined permissions were stripped; the Resource is sent and the harness asks before tools.
    AsksBeforeRunning,
    /// Unapproved permissions cannot be read or left out; the Resource is not sent until allowed.
    Unreadable,
}

impl PermissionsFact {
    /// The plain status text shown on the Permissions row.
    pub(crate) const fn text(self) -> &'static str {
        match self {
            Self::AsksBeforeRunning => ASKS_BEFORE_RUNNING,
            Self::Unreadable => PERMISSIONS_UNREADABLE,
        }
    }
}

/// The Permissions row state for `detail`, or `None` when nothing is declined.
pub(crate) const fn permissions_fact(
    detail: &engine::read_models::ResourceDetail,
) -> Option<PermissionsFact> {
    if detail.declined_permissions.is_empty() {
        return None;
    }
    Some(if detail.permissions_unreadable {
        PermissionsFact::Unreadable
    } else {
        PermissionsFact::AsksBeforeRunning
    })
}

/// The harnesses that read `copy`, each once, in the detail's Target order.
pub(super) fn copy_harnesses(
    detail: &engine::read_models::ResourceDetail,
    copy: &engine::read_models::TakenCopy,
) -> Vec<&'static str> {
    copy.target_ids
        .iter()
        .filter_map(|id| {
            detail
                .targets
                .iter()
                .find(|target| target.id.as_str() == id)
                .map(|target| runtime::harness_catalog::display_name(target.harness))
        })
        .fold(Vec::new(), |mut names, name| {
            if !names.contains(&name) {
                names.push(name);
            }
            names
        })
}

/// Which residual "Not synced" state a taken copy line represents and which action(s) it offers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TakenCopyKind {
    /// Kitling could not update the copy (fight guard or planning error): reason on hover, no
    /// action buttons.
    CouldntUpdate,
    /// Another Resource already holds the name: offers Open and Keep theirs.
    NameInUse,
    /// Copy cannot be read (e.g. invalid frontmatter): offers Show in Finder.
    Unreadable,
    /// Copy lives in an untrusted Project: offers Review project.
    UntrustedProject,
    /// The person's edited copy beside a plugin that now gives the harness the same item:
    /// offers Keep mine and Move to Trash.
    EditedBesidePlugin,
    /// A link where the harness takes the Resource that points nowhere: offers Remove link.
    BrokenLink,
    /// A link to a folder outside harness folders: offers Replace link with Kitling's copy and
    /// Show in Finder.
    LinkOutside,
    /// The harness has another version of the person's own: offers Review.
    NameTaken,
}

/// Residual "Not synced: …" lines for copies automatic sync left alone, in the detail's order.
pub(crate) fn taken_copy_lines(detail: &engine::read_models::ResourceDetail) -> Vec<String> {
    detail
        .taken_copies
        .iter()
        .map(|copy| {
            let names = copy_harnesses(detail, copy);
            let harnesses = harness_list(&names);
            match &copy.reason {
                engine::read_models::TakenCopyReason::CouldntUpdate(_) if names.len() > 1 => {
                    format!("Not synced: couldn't update the copy {harnesses} read")
                }
                engine::read_models::TakenCopyReason::CouldntUpdate(_) => {
                    format!("Not synced: couldn't update {harnesses}'s copy")
                }
                engine::read_models::TakenCopyReason::NameInUse(other) => format!(
                    "Not synced: the {} “{}” already uses this name in {harnesses}",
                    kind_label(other.kind).to_lowercase(),
                    domain::trust::visible_text(&other.name)
                ),
                engine::read_models::TakenCopyReason::Unreadable(why) => {
                    let why = domain::trust::visible_text(why);
                    if why.is_empty() {
                        format!("Not synced: {harnesses}'s copy can't be read.")
                    } else {
                        format!("Not synced: {harnesses}'s copy can't be read ({why}).")
                    }
                }
                engine::read_models::TakenCopyReason::UntrustedProject { project, .. } => {
                    let project = domain::trust::visible_text(project);
                    format!("Not synced: review {project} to sync its copy.")
                }
                engine::read_models::TakenCopyReason::EditedBesidePlugin { plugin, .. } => {
                    edited_beside_plugin_line(
                        &harnesses,
                        &domain::trust::visible_text(plugin),
                        detail.resource.kind,
                    )
                }
                engine::read_models::TakenCopyReason::BrokenLink { points_to, .. } => {
                    let points_to = domain::trust::visible_text(points_to);
                    format!("{harnesses}'s link to {points_to} is broken.")
                }
                engine::read_models::TakenCopyReason::LinkOutside { points_to } => {
                    let points_to = domain::trust::visible_text(points_to);
                    format!(
                        "{harnesses}'s {} folder has a link to {points_to}. Kitling doesn't write \
                         through links.",
                        kind_folder(detail.resource.kind)
                    )
                }
                engine::read_models::TakenCopyReason::NameTaken { .. } if names.len() > 1 => {
                    format!("{harnesses} have a different version")
                }
                engine::read_models::TakenCopyReason::NameTaken { .. } => {
                    format!("{harnesses} has a different version")
                }
            }
        })
        .collect()
}

/// "skills", "commands", …: the harness folder a kind lives in, as a line names it.
fn kind_folder(kind: domain::resource::ResourceKind) -> String {
    format!("{}s", kind_label(kind).to_lowercase())
}

/// Remove link / Replace link with Kitling's copy: removes only the link at the taken copy at
/// `index`, while it still points where the line said. `None` unless that line is a link line.
pub(crate) fn taken_copy_remove_link_mutation(
    detail: &engine::read_models::ResourceDetail,
    index: usize,
) -> Option<engine::mutations::LibraryMutation> {
    let copy = detail.taken_copies.get(index)?;
    let points_to = match &copy.reason {
        engine::read_models::TakenCopyReason::BrokenLink { points_to, .. }
        | engine::read_models::TakenCopyReason::LinkOutside { points_to } => points_to.clone(),
        _ => return None,
    };
    Some(engine::mutations::LibraryMutation::RemoveLink {
        resource_id: detail.resource.id.clone(),
        target_id: copy.target_ids.first()?.clone(),
        points_to,
    })
}

/// Replace: Kitling's version takes the place of the person's own copy at `index`, whose content
/// is saved into Version history first. `None` unless that line is a name taken.
pub(crate) fn taken_copy_replace_mutation(
    detail: &engine::read_models::ResourceDetail,
    index: usize,
) -> Option<engine::mutations::LibraryMutation> {
    let copy = detail.taken_copies.get(index)?;
    matches!(
        copy.reason,
        engine::read_models::TakenCopyReason::NameTaken { .. }
    )
    .then(|| engine::mutations::LibraryMutation::SyncCopies {
        resource_id: detail.resource.id.clone(),
        target_ids: copy.target_ids.clone(),
    })
}

/// Use version from …: the person's own copy at `index` becomes the Library's version. `None`
/// unless that line is a name taken by a version the Library can hold.
pub(crate) fn taken_copy_use_mutation(
    detail: &engine::read_models::ResourceDetail,
    index: usize,
) -> Option<engine::mutations::LibraryMutation> {
    let copy = detail.taken_copies.get(index)?;
    let version = copy.version.as_ref().filter(|version| version.can_use)?;
    Some(engine::mutations::LibraryMutation::UseHarnessCopy {
        resource_id: detail.resource.id.clone(),
        target_id: copy.target_ids.first()?.clone(),
        digest: version.digest.clone(),
        expected_head_revision_id: detail.head_revision_id.clone(),
    })
}

/// "Use version from Codex and Cursor".
pub(super) fn use_harness_version(harnesses: &str) -> String {
    format!("Use version from {harnesses}")
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum VersionSide {
    Library,
    Harness,
}

/// How far apart two versions were last changed before one is called the newer.
const CLEARLY_NEWER_MS: i64 = 60_000;

/// The side that was changed last, when that is clear. The Library's version of an item it took
/// from a harness is only known to be as old as that, so it is never the newer one.
pub(super) fn newer_side(
    version: &engine::read_models::CopyVersion,
    head_origin: Option<&domain::revision::RevisionOrigin>,
) -> Option<VersionSide> {
    let ahead = version
        .edited_at_ms?
        .checked_sub(version.library_changed_at_ms?)?;
    if ahead >= CLEARLY_NEWER_MS {
        Some(VersionSide::Harness)
    } else if ahead <= -CLEARLY_NEWER_MS && !was_taken_in(head_origin) {
        Some(VersionSide::Library)
    } else {
        None
    }
}

const fn was_taken_in(origin: Option<&domain::revision::RevisionOrigin>) -> bool {
    matches!(
        origin,
        Some(domain::revision::RevisionOrigin::AdoptedFromSource { .. })
    )
}

/// "changed Dec 31, 14:02" for the Library's version and the harness's; "added …" for a Library
/// version taken from a harness then. `None` for a time that isn't known; one ahead of the clock
/// reads as now.
pub(super) fn version_dates(
    version: &engine::read_models::CopyVersion,
    head_origin: Option<&domain::revision::RevisionOrigin>,
    now: chrono::DateTime<chrono::Local>,
) -> [Option<String>; 2] {
    let date = |at_ms: Option<i64>, did: &str| {
        let at = chrono::DateTime::from_timestamp_millis(at_ms?)?.min(now.to_utc());
        Some(format!(
            "{did} {}",
            super::version_history::parsed_version_time_label(at.fixed_offset(), now)
        ))
    };
    let library = if was_taken_in(head_origin) {
        "added"
    } else {
        "changed"
    };
    [
        date(version.library_changed_at_ms, library),
        date(version.edited_at_ms, "changed"),
    ]
}

/// "Cursor also loads this from Claude Code": where the person turned the Resource off and the
/// harness has it all the same.
pub(crate) fn also_loaded_lines(detail: &engine::read_models::ResourceDetail) -> Vec<String> {
    detail
        .also_loaded
        .iter()
        .filter_map(|also| {
            let harness = detail
                .targets
                .iter()
                .find(|target| target.id.as_str() == also.target_id)?
                .harness;
            Some(format!(
                "{} also loads this from {}",
                runtime::harness_catalog::display_name(harness),
                runtime::harness_catalog::display_name(also.from)
            ))
        })
        .collect()
}

/// "You edited Kitling's copy in Claude Code, and plugin cloudflare now gives Claude Code this
/// skill too."
pub(crate) fn edited_beside_plugin_line(
    harness: &str,
    plugin: &str,
    kind: domain::resource::ResourceKind,
) -> String {
    format!(
        "You edited Kitling's copy in {harness}, and plugin {plugin} now gives {harness} this {} \
         too.",
        kind_label(kind).to_lowercase()
    )
}

/// The Move to Trash prompt for an edited copy beside a plugin: title and detail.
pub(crate) fn edited_copy_trash_prompt(harness: &str, plugin: &str) -> (String, String) {
    (
        format!("Move your edited copy in {harness} to the Trash?"),
        format!(
            "{harness} keeps getting it from plugin {plugin}. You can put your copy back from \
             the Trash."
        ),
    )
}

/// What saving `detail` says when harnesses keep a different version, and the line to review.
pub(crate) fn saved_beside_another_version(
    detail: &engine::read_models::ResourceDetail,
) -> Option<(String, usize)> {
    let mut first = None;
    let mut names = Vec::new();
    for (index, copy) in detail.taken_copies.iter().enumerate() {
        if matches!(
            copy.reason,
            engine::read_models::TakenCopyReason::NameTaken { .. }
        ) {
            first.get_or_insert(index);
            for name in copy_harnesses(detail, copy) {
                if !names.contains(&name) {
                    names.push(name);
                }
            }
        }
    }
    Some((crate::presenters::saved_but_not_updated(&names)?, first?))
}

/// The residual kind of each taken copy line, in [`taken_copy_lines`]'s order.
pub(crate) fn taken_copy_kinds(detail: &engine::read_models::ResourceDetail) -> Vec<TakenCopyKind> {
    detail
        .taken_copies
        .iter()
        .map(|copy| match &copy.reason {
            engine::read_models::TakenCopyReason::CouldntUpdate(_) => TakenCopyKind::CouldntUpdate,
            engine::read_models::TakenCopyReason::NameInUse(_) => TakenCopyKind::NameInUse,
            engine::read_models::TakenCopyReason::Unreadable(_) => TakenCopyKind::Unreadable,
            engine::read_models::TakenCopyReason::UntrustedProject { .. } => {
                TakenCopyKind::UntrustedProject
            }
            engine::read_models::TakenCopyReason::EditedBesidePlugin { .. } => {
                TakenCopyKind::EditedBesidePlugin
            }
            engine::read_models::TakenCopyReason::BrokenLink { .. } => TakenCopyKind::BrokenLink,
            engine::read_models::TakenCopyReason::LinkOutside { .. } => TakenCopyKind::LinkOutside,
            engine::read_models::TakenCopyReason::NameTaken { .. } => TakenCopyKind::NameTaken,
        })
        .collect()
}

/// Why Kitling could not update each taken copy, in [`taken_copy_lines`]'s order; `None` for
/// other residual reasons.
pub(crate) fn taken_copy_reasons(
    detail: &engine::read_models::ResourceDetail,
) -> Vec<Option<String>> {
    detail
        .taken_copies
        .iter()
        .map(|copy| match &copy.reason {
            engine::read_models::TakenCopyReason::CouldntUpdate(reason) => {
                Some(domain::trust::visible_text(reason))
            }
            _ => None,
        })
        .collect()
}

/// The other Resource whose copy holds each taken copy's place, in [`taken_copy_lines`]'s
/// order: its line offers Open (that Resource) and Keep theirs.
pub(crate) fn taken_copy_holders(
    detail: &engine::read_models::ResourceDetail,
) -> Vec<Option<domain::identifiers::ResourceId>> {
    detail.taken_copies.iter().map(copy_holder).collect()
}

fn copy_holder(copy: &engine::read_models::TakenCopy) -> Option<domain::identifiers::ResourceId> {
    match &copy.reason {
        engine::read_models::TakenCopyReason::NameInUse(other) => Some(other.resource_id.clone()),
        _ => None,
    }
}

/// The Project whose untrusted copy the `index`th taken copy line names, for Review project.
pub(crate) fn taken_copy_project(
    detail: &engine::read_models::ResourceDetail,
    index: usize,
) -> Option<String> {
    match &detail.taken_copies.get(index)?.reason {
        engine::read_models::TakenCopyReason::UntrustedProject { project_id, .. } => {
            Some(project_id.clone())
        }
        _ => None,
    }
}

/// The Targets the taken copy lines name, so the attention count leaves their copies out.
pub(crate) fn taken_copy_targets(detail: &engine::read_models::ResourceDetail) -> Vec<String> {
    detail
        .taken_copies
        .iter()
        .flat_map(|copy| copy.target_ids.iter().cloned())
        .collect()
}

/// Keep theirs on a `NameInUse` taken copy line: stops sending the Resource to each Target that
/// reads that copy.
pub(crate) fn taken_copy_keep_mutations(
    detail: &engine::read_models::ResourceDetail,
    index: usize,
) -> Vec<engine::mutations::LibraryMutation> {
    let Some(copy) = detail.taken_copies.get(index) else {
        return Vec::new();
    };
    let resource_id = detail.resource.id.clone();
    copy.target_ids
        .iter()
        .map(
            |target_id| engine::mutations::LibraryMutation::ExcludeTarget {
                resource_id: resource_id.clone(),
                target_id: target_id.clone(),
            },
        )
        .collect()
}

/// "Codex", "Codex and Cursor", "Claude Code, Codex and Cursor"; "An AI harness" for none.
/// Up to three harnesses by name, else two and how many others: "Codex, Pi and 10 others".
pub(crate) fn some_harnesses(names: &[&str]) -> String {
    match names {
        [first, second, rest @ ..] if rest.len() > 1 => {
            format!("{first}, {second} and {} others", rest.len())
        }
        names => harness_list(names),
    }
}

pub(super) fn harness_list(names: &[&str]) -> String {
    if names.is_empty() {
        "An AI harness".to_owned()
    } else {
        join_names(names)
    }
}

/// What a delivery choice (Keep theirs, Replace, Send, Allow) that changed nothing says: the
/// action, then the Library's reason.
pub(crate) fn delivery_choice_failed(
    mutation: &engine::mutations::LibraryMutation,
    reason: &str,
) -> String {
    use engine::mutations::LibraryMutation;
    let action = match mutation {
        LibraryMutation::SyncCopies { .. } => "Couldn’t sync the copy",
        LibraryMutation::UseHarnessCopy { .. } => "Couldn’t use that version",
        LibraryMutation::ExcludeTarget { .. } => "Couldn’t keep their copy",
        LibraryMutation::ReplaceInstructionFile { .. } => "Couldn’t replace the file",
        LibraryMutation::IncludeTarget { .. } => "Couldn’t send it there",
        LibraryMutation::ApproveFiles { .. } => "Couldn’t allow the permissions",
        _ => "Couldn’t make that change",
    };
    let reason = domain::trust::visible_text(reason.trim().trim_end_matches('.'));
    if reason.is_empty() {
        format!("{action}. Try again.")
    } else {
        format!("{action}: {reason}.")
    }
}

/// More actions' item, the selection bar's button, and the Off fact's button that switch a
/// Skill, Agent or Command off, or on again. An Instruction has neither.
pub(crate) const TURN_OFF: &str = "Turn off";
pub(crate) const TURN_ON: &str = "Turn on";
/// The word an Off Resource's row leads its description with, and adds to its accessible name.
pub(crate) const OFF: &str = "Off";

/// What the switch of a Resource that is `off` offers: Turn on once it is off.
pub(crate) const fn turn_off_label(off: bool) -> &'static str {
    if off { TURN_ON } else { TURN_OFF }
}

/// Why an Off Resource is off where it is, for the first line of its details beside the Off
/// badge: "In your Library only", or, where Turn off left a copy in a harness folder (one
/// changed there, or the user's own), "Cursor still has your own copy". `None` while the
/// Resource is on.
pub(crate) fn off_fact(detail: &engine::read_models::ResourceDetail) -> Option<String> {
    if !detail.off {
        return None;
    }
    // Turn off removed every copy Kitling wrote that was still as it wrote it, so a receipt
    // left is a changed copy; a present source is the user's own.
    let harnesses = detail
        .installation_receipts
        .iter()
        .map(|receipt| receipt.harness)
        .chain(
            detail
                .resource
                .sources
                .iter()
                .filter(|source| source.status != SourceStatus::Missing)
                .map(|source| source.harness),
        )
        .fold(Vec::new(), |mut names, harness| {
            let name = runtime::harness_catalog::display_name(harness);
            if !names.contains(&name) {
                names.push(name);
            }
            names
        });
    Some(match harnesses.as_slice() {
        [] => "In your Library only".to_owned(),
        [one] => format!("{one} still has your own copy"),
        names => format!("{} still have your own copies", join_names(names)),
    })
}

/// Turn off (or Turn on) of `names` changed nothing: which, then the Library's reason.
pub(crate) fn turn_off_failed(switch: Switch, names: &[String], reason: &str) -> String {
    let action = match switch {
        Switch::Off => "turn off",
        Switch::On => "turn on",
    };
    let names = switched_names(names);
    let reason = domain::trust::visible_text(reason.trim().trim_end_matches('.'));
    if reason.is_empty() {
        format!("Couldn’t {action} {names}. Try again.")
    } else {
        format!("Couldn’t {action} {names}: {reason}.")
    }
}

/// What Turn off (or Turn on) from the selection or Usage did, where no details show it:
/// "Turned off Code Review", "Turned off Code Review and SQL Review", "Turned off 3 resources".
pub(crate) fn turned_off_notice(switch: Switch, names: &[String]) -> String {
    let action = match switch {
        Switch::Off => "Turned off",
        Switch::On => "Turned on",
    };
    format!("{action} {}", switched_names(names))
}

/// A Turn off (or Turn on) that left some of its Resources as they were: which changed, which
/// didn't, and the Library's reason. "Turned off Code Review. Couldn’t turn off House Rules:
/// Instructions can't be turned off."
pub(crate) fn turn_off_report(
    switch: Switch,
    done: &[String],
    left: &[String],
    reason: &str,
) -> String {
    let failed = turn_off_failed(switch, left, reason);
    if done.is_empty() {
        failed
    } else {
        format!("{}. {failed}", turned_off_notice(switch, done))
    }
}

/// One or two Resources by name, more by count.
fn switched_names(names: &[String]) -> String {
    match names {
        [one] => domain::trust::visible_text(one),
        [first, second] => format!(
            "{} and {}",
            domain::trust::visible_text(first),
            domain::trust::visible_text(second)
        ),
        many => format!("{} resources", many.len()),
    }
}

/// The action that removes Kitling's own copy at a Target an enabled harness plugin provides.
pub(crate) const REMOVE_COPY: &str = "Remove copy";
/// [`REMOVE_COPY`] while it runs.
pub(crate) const REMOVING_COPY: &str = "Removing";
/// The plugin line once Kitling's copy is gone.
pub(crate) const COPY_REMOVED: &str = "Copy removed";
/// The plugin line when Kitling's copy there has the user's own edits; its taken copy line
/// offers the choices.
pub(crate) const COPY_EDITED: &str = "Has its own edits";
/// Remove copy found the copy changed, shared, or no longer provided: nothing was removed.
pub(crate) const COPY_CHANGED: &str = "Copy changed. Nothing removed.";
/// Remove copy could not run or the Library refused it: nothing was removed.
pub(crate) const COPY_NOT_REMOVED: &str = "Couldn’t remove copy";

/// Where a Remove copy stands, kept by the Resources route for one Target of one Resource.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PluginCopyRemoval {
    pub(crate) resource_id: domain::identifiers::ResourceId,
    pub(crate) target_id: String,
    pub(crate) phase: PluginCopyPhase,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PluginCopyPhase {
    /// Asked, planned, or submitted; not finished.
    Removing,
    Removed,
    /// Nothing was removed, for this reason ([`COPY_CHANGED`] or [`COPY_NOT_REMOVED`]).
    Failed(&'static str),
}

/// What a plugin line says or offers after its label and reason. Each state replaces the one
/// before it in place.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PluginLineState {
    /// Nothing of Kitling's there to act on.
    Settled,
    /// Kitling's own copy can be removed on its own: Remove copy.
    Removable,
    /// Remove copy is running: a busy Remove copy.
    Removing,
    /// "Copy removed".
    Removed,
    /// Kitling's copy has the user's edits: "Has its own edits", never Remove copy; its taken
    /// copy line offers the choices.
    Edited,
    /// Nothing was removed: the reason, with Try again while the copy is still removable.
    Failed { text: &'static str, retry: bool },
}

/// The plugin line's action that uninstalls the plugin from its harness with the harness's own
/// command: the only way to stop the harness loading the Resource from its plugin.
pub(crate) const UNINSTALL_PLUGIN: &str = "Uninstall plugin";
/// [`UNINSTALL_PLUGIN`] while the harness's command runs.
pub(crate) const UNINSTALLING_PLUGIN: &str = "Uninstalling";
/// The plugin line once the harness's command uninstalled it, until the next observation of
/// the harness's plugins drops the line.
pub(crate) const PLUGIN_UNINSTALLED: &str = "Plugin uninstalled";

/// Where an Uninstall plugin stands, kept by the Resources route for one plugin of one harness:
/// it changes every Resource the plugin provides, not one.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PluginUninstall {
    /// The Resource it was asked from. Its details show when the plugin is really gone.
    pub(crate) resource_id: domain::identifiers::ResourceId,
    pub(crate) harness: domain::harness::HarnessId,
    pub(crate) plugin_id: String,
    pub(crate) phase: PluginUninstallPhase,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum PluginUninstallPhase {
    Running,
    Uninstalled,
    /// The harness's command did not uninstall it; why, in its words.
    Failed(String),
}

/// What a plugin line offers for uninstalling its plugin, when Kitling can run the harness's
/// own command for it: a user-scope plugin with a plain id.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum PluginUninstallState {
    Offered,
    Running,
    Uninstalled,
    /// Nothing was uninstalled: why, with Try again.
    Failed(String),
}

/// The Uninstall plugin alert's title and detail: what leaves the harness with the plugin, and
/// the command Kitling runs. `also` names the other harnesses that load the same plugin from
/// `harness` (Cursor loads Claude Code's plugins), which stop loading it too.
pub(crate) fn uninstall_plugin_prompt(
    harness: &str,
    plugin: &str,
    plugin_id: &str,
    also: &[&str],
) -> (String, String) {
    let also = match also {
        [] => String::new(),
        names => format!(
            " {} {} {harness}’s plugins, so it stops loading {plugin} too.",
            crate::presenters::join_names(names),
            if names.len() == 1 { "loads" } else { "load" }
        ),
    };
    (
        format!("Uninstall {plugin} from {harness}?"),
        format!(
            "{harness} stops loading every skill, agent and command in {plugin}, and its hooks \
             and MCP servers.{also} Kitling runs {harness}’s own uninstall for {plugin_id}."
        ),
    )
}

/// The plugin line when an Uninstall plugin did not uninstall it: why, in the harness's words
/// when it said any. The line says so in place of a notice, with Try again beside it.
pub(crate) fn plugin_uninstall_failed(reason: &str) -> String {
    if reason.is_empty() {
        "Couldn’t uninstall".to_owned()
    } else {
        format!("Couldn’t uninstall: {reason}")
    }
}

/// One Target an enabled harness plugin provides the Resource to, as the Source row names
/// it: "Claude Code plugin", or "Claude Code plugin in comfy-app" for a Project.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PluginLine {
    pub(crate) target_id: String,
    pub(crate) harness: domain::harness::HarnessId,
    pub(crate) text: String,
    /// The ⓘ reason: "Loaded from its own plugin, acme-tools."
    pub(crate) reason: String,
    pub(crate) state: PluginLineState,
    /// The line a Remove copy started from: focus lands on its reason when the action goes.
    pub(crate) acted_on: bool,
    /// Uninstall plugin, when the harness's own command can uninstall this plugin.
    pub(crate) uninstall: Option<PluginUninstallState>,
    /// A plugin the harness may load a skill of this name from, though Kitling can't tell
    /// whether it is on (Cursor's marketplace plugins): the Target still gets Kitling's copy.
    pub(crate) maybe: bool,
}

/// The Resource's plugin-provided Targets, in the detail's Target order, with where a Remove
/// copy on `removal` and an Uninstall plugin on `uninstall` stand.
pub(crate) fn plugin_lines(
    detail: &engine::read_models::ResourceDetail,
    removal: Option<&PluginCopyRemoval>,
    uninstall: Option<&PluginUninstall>,
) -> Vec<PluginLine> {
    detail
        .targets
        .iter()
        .filter_map(|target| {
            let provided = detail.plugin_providing(target.id.as_str())?;
            let harness = runtime::harness_catalog::display_name(target.harness);
            let text = match target.scope {
                domain::resource::Scope::User => format!("{harness} plugin"),
                domain::resource::Scope::Project => format!(
                    "{harness} plugin in {}",
                    domain::trust::visible_text(&target.label)
                ),
            };
            let owner = provided.from.unwrap_or(target.harness);
            let phase = removal
                .filter(|removal| {
                    removal.resource_id == detail.resource.id
                        && removal.target_id == target.id.as_str()
                })
                .map(|removal| removal.phase);
            let removable = detail.removable_copy(target.id.as_str()).is_some();
            let edited = detail.installation_receipts.iter().any(|receipt| {
                receipt.target_id.as_str() == target.id.as_str()
                    && receipt.status == InstallationStatus::Modified
            });
            let state = match phase {
                Some(PluginCopyPhase::Removing) => PluginLineState::Removing,
                _ if edited => PluginLineState::Edited,
                Some(PluginCopyPhase::Removed) => PluginLineState::Removed,
                Some(PluginCopyPhase::Failed(text)) => PluginLineState::Failed {
                    text,
                    retry: removable,
                },
                None if removable => PluginLineState::Removable,
                None => PluginLineState::Settled,
            };
            Some(PluginLine {
                target_id: target.id.to_string(),
                harness: target.harness,
                text,
                reason: match (
                    provided.switch.as_ref().is_some_and(|switch| switch.off),
                    provided.from,
                ) {
                    (true, Some(owner)) => format!(
                        "Turned off here; {}’s {} plugin still has it.",
                        runtime::harness_catalog::display_name(owner),
                        provided.plugin
                    ),
                    (true, None) => format!("Turned off in its own plugin, {}.", provided.plugin),
                    (false, Some(owner)) => format!(
                        "Loaded from {}’s {} plugin.",
                        runtime::harness_catalog::display_name(owner),
                        provided.plugin
                    ),
                    (false, None) => format!("Loaded from its own plugin, {}.", provided.plugin),
                },
                state,
                acted_on: phase.is_some(),
                // Another harness's plugin is uninstalled with that harness's own command.
                uninstall: provided
                    .plugin_id
                    .as_deref()
                    .filter(|id| {
                        runtime::harness_cli::can_uninstall_plugins(owner)
                            && runtime::harness_cli::plain_plugin_id(id)
                    })
                    .map(|id| {
                        uninstall
                            .filter(|running| running.harness == owner && running.plugin_id == id)
                            .map_or(PluginUninstallState::Offered, |running| {
                                match &running.phase {
                                    PluginUninstallPhase::Running => PluginUninstallState::Running,
                                    PluginUninstallPhase::Uninstalled => {
                                        PluginUninstallState::Uninstalled
                                    }
                                    PluginUninstallPhase::Failed(reason) => {
                                        PluginUninstallState::Failed(reason.clone())
                                    }
                                }
                            })
                    }),
                maybe: false,
            })
        })
        .chain(maybe_plugin_lines(detail))
        .collect()
}

/// The lines for plugins a harness may load a skill of this name from, though Kitling can't tell
/// whether they are on: Cursor's own marketplace plugins, which only its account knows are on
/// and only its Plugins settings uninstall.
fn maybe_plugin_lines(
    detail: &engine::read_models::ResourceDetail,
) -> impl Iterator<Item = PluginLine> + '_ {
    detail.plugin_may_load.iter().filter_map(|load| {
        let target = detail.targets.iter().find(|target| {
            target.harness == load.harness && target.scope == domain::resource::Scope::User
        })?;
        let harness = runtime::harness_catalog::display_name(load.harness);
        Some(PluginLine {
            target_id: target.id.to_string(),
            harness: load.harness,
            text: format!("{harness}’s {} plugin may have one too", load.plugin),
            reason: format!(
                "{harness} may load a skill with this name from its {} plugin. Only \
                 {harness}’s Plugins settings can uninstall it.",
                load.plugin
            ),
            state: PluginLineState::Settled,
            acted_on: false,
            uninstall: None,
            maybe: true,
        })
    })
}

/// The Remove copy alert's detail: the plugin by name and, when the harness records it, by the
/// repository its marketplace came from, so a look-alike name cannot pass for another plugin.
/// Both are visible text already.
pub(crate) fn remove_copy_prompt_detail(
    harness: &str,
    provided: &engine::read_models::PluginProvidedTarget,
) -> String {
    let plugin = provided.marketplace_repository.as_ref().map_or_else(
        || provided.plugin.clone(),
        |repository| format!("{} ({repository})", provided.plugin),
    );
    format!("{harness} loads it from {plugin}. Nothing else is removed.")
}

/// The details' banner for a skill whose source's updates wait: why, in words, and what it
/// offers. One banner at a time.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct FollowBanner {
    pub(crate) title: &'static str,
    pub(crate) body: String,
    /// Use update: take the source's version it kept out.
    pub(crate) use_update: bool,
    /// Resume updates: take the source's updates again.
    pub(crate) resume: bool,
    /// See changes: what the waiting update would change, before Use update.
    pub(crate) see_changes: bool,
}

/// The banner for a skill that follows `source` (its list name) and takes its updates as
/// `state`; `None` while updates apply as they arrive.
pub(crate) fn follow_banner(
    state: engine::upstream::FollowState,
    source: &str,
) -> Option<FollowBanner> {
    use engine::upstream::{FollowState, PauseReason, WaitingBecause};
    let (title, body, use_update, resume) = match state {
        FollowState::Following => return None,
        FollowState::Paused(PauseReason::WentBack) => (
            UPDATES_PAUSED,
            format!(
                "You went back to an earlier version, so updates from {source} won't replace it."
            ),
            false,
            true,
        ),
        FollowState::Paused(PauseReason::Chosen) => (
            UPDATES_PAUSED,
            format!("You paused updates from {source}."),
            false,
            true,
        ),
        // The before-update eval check holds updates until it has tested them.
        FollowState::Paused(PauseReason::Checking) => (
            UPDATES_PAUSED,
            format!("Updates from {source} are tested in Evals before they apply."),
            false,
            false,
        ),
        FollowState::Paused(PauseReason::Regressed) => (
            UPDATES_PAUSED,
            format!("An update from {source} tested worse, so it wasn't applied."),
            false,
            true,
        ),
        FollowState::UpdateWaiting(WaitingBecause::Paused(PauseReason::Regressed)) => (
            UPDATE_AVAILABLE,
            format!(
                "{source}'s update tested worse than this version in Evals, so it wasn't applied."
            ),
            true,
            false,
        ),
        FollowState::Paused(PauseReason::Unfinished) => (
            UPDATES_PAUSED,
            format!("An update from {source} couldn't finish its check, so it wasn't applied."),
            false,
            true,
        ),
        // A trial that never finishes counts as failed: the update waits for the person.
        FollowState::UpdateWaiting(WaitingBecause::Paused(PauseReason::Unfinished)) => (
            UPDATE_AVAILABLE,
            format!("{source}'s update couldn't finish its check in Evals, so it wasn't applied."),
            true,
            false,
        ),
        FollowState::Paused(PauseReason::TooClose) => (
            UPDATES_PAUSED,
            format!(
                "An update from {source} tested lower, too close to call, so it wasn't applied."
            ),
            false,
            true,
        ),
        // Updates stay safe: a result that moved down without a certain answer waits for the
        // person.
        FollowState::UpdateWaiting(WaitingBecause::Paused(PauseReason::TooClose)) => (
            UPDATE_AVAILABLE,
            format!(
                "{source}'s update tested lower in Evals, too close to call, so it wasn't applied."
            ),
            true,
            false,
        ),
        FollowState::UpdateWaiting(WaitingBecause::Paused(PauseReason::Checking)) => (
            UPDATE_AVAILABLE,
            format!("{source} has an update. Evals is testing it before it applies."),
            true,
            false,
        ),
        FollowState::UpdateWaiting(WaitingBecause::Edited) => (
            UPDATE_AVAILABLE,
            format!("{source} has an update. You've changed this skill, so it wasn't applied."),
            true,
            false,
        ),
        FollowState::UpdateWaiting(WaitingBecause::Paused(_)) => (
            UPDATE_AVAILABLE,
            "Updates are paused for this skill.".to_owned(),
            true,
            true,
        ),
    };
    Some(FollowBanner {
        title,
        body,
        use_update,
        resume,
        // An update that waits can be read before it is used.
        see_changes: use_update,
    })
}

/// The follow banner's line while the update's check in Evals is stopped.
pub(crate) fn check_stopped_follow(source: &str) -> String {
    format!("{source} has an update. Its check in Evals stopped, so it hasn't applied.")
}

/// The banner's titles, which a list row also shows after where it came from.
pub(crate) const UPDATES_PAUSED: &str =
    crate::routes::discover::sources::source_presenters::UPDATES_PAUSED;
pub(crate) const UPDATE_AVAILABLE: &str = "Update available";
/// The banner's buttons.
pub(crate) const USE_UPDATE: &str = "Use update";

/// The Versions fact: "3 versions, changed 2m ago", "1 version, added 30m ago",
/// "1 version and 1 saved copy, added 30m ago", or "32+ versions, …" when `more` says the count
/// stopped at its limit.
pub(crate) fn versions_fact(count: usize, more: bool, saved_copies: usize, when: &str) -> String {
    let plus = if more { "+" } else { "" };
    let saved = match saved_copies {
        0 => String::new(),
        1 => " and 1 saved copy".to_owned(),
        saved_count => format!(" and {saved_count} saved copies"),
    };
    if count == 1 && !more {
        format!("1 version{saved}, added {when}")
    } else {
        format!("{count}{plus} versions{saved}, changed {when}")
    }
}

/// Badge for a Library resource that has no present copy in any harness.
pub(crate) const NOT_INSTALLED_ANYWHERE_LABEL: &str = "Not installed anywhere";
/// [`NOT_INSTALLED_ANYWHERE_LABEL`] as it reads inside a row's accessible name.
pub(crate) const NOT_INSTALLED_ANYWHERE_PHRASE: &str = "not installed anywhere";

/// A resource is installed nowhere when it had native sources, every one of them is `Missing`,
/// and no installation is active. A resource that never had a source is not flagged.
pub(crate) fn not_installed_anywhere(
    source_statuses: impl IntoIterator<Item = SourceStatus>,
    installation_statuses: impl IntoIterator<Item = InstallationStatus>,
) -> bool {
    let mut sources = source_statuses.into_iter().peekable();
    sources.peek().is_some()
        && sources.all(|status| status == SourceStatus::Missing)
        && installation_statuses.into_iter().all(|status| {
            matches!(
                status,
                InstallationStatus::Missing | InstallationStatus::NotInstalled
            )
        })
}

/// [`not_installed_anywhere`] for a loaded Resource detail.
///
/// A harness that loads the Resource from a plugin has it, so such a Resource is
/// installed somewhere even with no copy of Kitling's left.
pub(crate) fn resource_detail_not_installed_anywhere(
    detail: &engine::read_models::ResourceDetail,
) -> bool {
    detail.plugin_provided.is_empty()
        && not_installed_anywhere(
            detail.resource.sources.iter().map(|source| source.status),
            detail
                .installation_receipts
                .iter()
                .map(|receipt| receipt.status),
        )
}

/// How a skill's Markdown reads, wherever it is shown.
pub(crate) fn resource_text_style(cx: &App) -> TextViewStyle {
    TextViewStyle {
        paragraph_gap: rems(RESOURCE_CONTENT_PARAGRAPH_GAP_REM),
        heading_base_font_size: px(RESOURCE_CONTENT_BODY_FONT_SIZE_PX),
        highlight_theme: cx.theme().highlight_theme.clone(),
        is_dark: cx.theme().mode.is_dark(),
        ..TextViewStyle::default()
    }
    .heading_font_size(|level, _| px(resource_content_heading_font_size_px(level)))
}

/// A skill's Markdown as a selectable block that the page around it scrolls.
pub(crate) fn resource_markdown(state: &Entity<TextViewState>, style: TextViewStyle) -> TextView {
    TextView::new(state)
        .style(style)
        .selectable(true)
        .scrollable(false)
        .text_size(px(RESOURCE_CONTENT_BODY_FONT_SIZE_PX))
        .line_height(px(RESOURCE_CONTENT_LINE_HEIGHT_PX))
        .w_full()
}

pub(crate) fn detail_content_preview(content: &str) -> (String, bool) {
    if content.len() <= DETAIL_CONTENT_PREVIEW_BYTES {
        return (content.to_owned(), false);
    }
    let mut end = DETAIL_CONTENT_PREVIEW_BYTES;
    while !content.is_char_boundary(end) {
        end -= 1;
    }
    (
        format!(
            "{}\n\n[Preview truncated at {} KiB]",
            &content[..end],
            DETAIL_CONTENT_PREVIEW_BYTES / 1024
        ),
        true,
    )
}

/// `markdown` without an opening `# Title` line that only repeats the Resource's `name`, which
/// the details' header already shows. Any other opening, and a body that is only that title,
/// stay as written. Only what is shown changes; the stored content keeps its title.
pub(crate) fn without_repeated_title<'a>(markdown: &'a str, name: &str) -> &'a str {
    let name = name.trim();
    let start = markdown.trim_start_matches(['\r', '\n']);
    let (first, rest) = start.split_once('\n').unwrap_or((start, ""));
    let repeats_name = first
        .trim_end_matches('\r')
        .strip_prefix("# ")
        .is_some_and(|title| {
            !name.is_empty() && title.trim().to_lowercase() == name.to_lowercase()
        });
    let rest = rest.trim_start_matches(['\r', '\n']);
    if repeats_name && !rest.trim().is_empty() {
        rest
    } else {
        markdown
    }
}

/// `content` without the second of two identical `# Title` lines that open its body (after any
/// frontmatter), with the blank lines between them; `None` when the body does not open so.
/// Some older bodies repeat their title this way; the details offer to remove one.
pub(crate) fn duplicate_leading_title(content: &str) -> Option<String> {
    let (start, end) = duplicate_title_span(content)?;
    Some(format!("{}{}", &content[..start], &content[end..]))
}

/// Whether `content`'s body opens with the same `# Title` line twice
/// ([`duplicate_leading_title`]), without building the fixed content.
pub(crate) fn has_duplicate_leading_title(content: &str) -> bool {
    duplicate_title_span(content).is_some()
}

/// The byte range [`duplicate_leading_title`] removes: from the end of the first title line
/// to the end of the second.
fn duplicate_title_span(content: &str) -> Option<(usize, usize)> {
    let body = resource_content_body(content);
    let body_start = content.len() - body.len();
    let first_start = body_start + (body.len() - body.trim_start_matches(['\r', '\n']).len());
    let first_end = content[first_start..]
        .find('\n')
        .map(|offset| first_start + offset + 1)?;
    let title = content[first_start..first_end].trim_end_matches(['\r', '\n']);
    if title
        .strip_prefix("# ")
        .is_none_or(|text| text.trim().is_empty())
    {
        return None;
    }
    let rest = &content[first_end..];
    let second_start = first_end + (rest.len() - rest.trim_start_matches(['\r', '\n']).len());
    let second_end = content[second_start..]
        .find('\n')
        .map_or(content.len(), |offset| second_start + offset + 1);
    let second = content[second_start..second_end].trim_end_matches(['\r', '\n']);
    (second == title).then_some((first_end, second_end))
}

pub(crate) fn resource_content_body(content: &str) -> &str {
    let Some(first_line_end) = content.find('\n') else {
        return content;
    };
    if content[..first_line_end].trim_end_matches('\r') != "---" {
        return content;
    }

    let mut line_start = first_line_end + 1;
    while line_start < content.len() {
        let line_end = content[line_start..]
            .find('\n')
            .map_or(content.len(), |relative| line_start + relative);
        if content[line_start..line_end].trim_end_matches('\r') == "---" {
            let body_start = if line_end < content.len() {
                line_end + 1
            } else {
                line_end
            };
            return content[body_start..].trim_start_matches(['\r', '\n']);
        }
        if line_end == content.len() {
            break;
        }
        line_start = line_end + 1;
    }
    content
}

pub(crate) const RESOURCE_CONTENT_BODY_FONT_SIZE_PX: f32 = 14.;
pub(crate) const RESOURCE_CONTENT_LINE_HEIGHT_PX: f32 = 22.;
pub(crate) const RESOURCE_CONTENT_VERTICAL_PADDING_PX: f32 = 16.;
pub(crate) const RESOURCE_CONTENT_PARAGRAPH_GAP_REM: f32 = 1.;
pub(crate) const RESOURCE_CONTENT_MAX_WIDTH: f32 = 640.;
pub(crate) const RESOURCE_DETAIL_READER_MAX_WIDTH: f32 =
    desktop_ui::tokens::PAGE_GUTTER.mul_add(2., RESOURCE_CONTENT_MAX_WIDTH);
/// Heading sizes in Preview: H1 matches the pane title (`text_lg`) and never outranks it.
pub(crate) const fn resource_content_heading_font_size_px(level: u8) -> f32 {
    match level {
        1 => 18.,
        2 => 16.,
        3 => 15.,
        _ => 14.,
    }
}

pub(crate) fn resource_edit_status_label(
    status: ResourceEditStatus,
    draft_persistence: DraftPersistence,
) -> &'static str {
    match status {
        ResourceEditStatus::Clean | ResourceEditStatus::Dirty
            if draft_persistence == DraftPersistence::Error =>
        {
            "Local draft not saved"
        }
        ResourceEditStatus::Clean if draft_persistence == DraftPersistence::Clean => "Saved",
        ResourceEditStatus::Clean => "Saving local draft",
        ResourceEditStatus::Dirty => "Unsaved changes",
        ResourceEditStatus::Invalid => "Needs attention: fix the highlighted fields",
        ResourceEditStatus::Saving => "Saving changes",
        ResourceEditStatus::Error => "Save failed: retry",
        ResourceEditStatus::Conflict => "Changed on disk: review",
    }
}

pub(crate) fn resource_edit_status_compact_label(
    status: ResourceEditStatus,
    draft_persistence: DraftPersistence,
) -> &'static str {
    match status {
        ResourceEditStatus::Clean | ResourceEditStatus::Dirty
            if draft_persistence == DraftPersistence::Error =>
        {
            "Draft error"
        }
        ResourceEditStatus::Clean if draft_persistence == DraftPersistence::Clean => "Saved",
        ResourceEditStatus::Clean => "Drafting",
        ResourceEditStatus::Dirty => "Unsaved",
        ResourceEditStatus::Invalid => "Fix errors",
        ResourceEditStatus::Saving => "Saving",
        ResourceEditStatus::Error => "Save failed",
        ResourceEditStatus::Conflict => "Conflict",
    }
}

pub(crate) fn render_resource_edit_status(
    edit_status: Option<ResourceEditStatus>,
    draft_persistence: DraftPersistence,
    draft_error: Option<&SharedString>,
    saved_feedback: bool,
    cx: &App,
) -> Option<gpui::AnyElement> {
    let status = edit_status?;
    if status == ResourceEditStatus::Clean
        && draft_persistence == DraftPersistence::Clean
        && !saved_feedback
    {
        return None;
    }
    let draft_failed = matches!(
        status,
        ResourceEditStatus::Clean | ResourceEditStatus::Dirty
    ) && draft_persistence == DraftPersistence::Error;
    let (icon, foreground, background, is_saving) = match status {
        _ if draft_failed => (
            IconName::CircleX,
            cx.theme().danger,
            cx.theme().danger.opacity(0.12),
            false,
        ),
        ResourceEditStatus::Clean if draft_persistence == DraftPersistence::Clean => (
            IconName::CircleCheck,
            cx.theme().muted_foreground,
            cx.theme().muted.opacity(0.6),
            false,
        ),
        ResourceEditStatus::Clean => (
            IconName::LoaderCircle,
            cx.theme().muted_foreground,
            cx.theme().muted,
            true,
        ),
        ResourceEditStatus::Dirty | ResourceEditStatus::Invalid => (
            IconName::TriangleAlert,
            cx.theme().warning,
            cx.theme().warning.opacity(0.14),
            false,
        ),
        ResourceEditStatus::Saving => (
            IconName::LoaderCircle,
            cx.theme().primary,
            cx.theme().primary.opacity(0.1),
            true,
        ),
        ResourceEditStatus::Error => (
            IconName::CircleX,
            cx.theme().danger,
            cx.theme().danger.opacity(0.12),
            false,
        ),
        ResourceEditStatus::Conflict => (
            IconName::TriangleAlert,
            cx.theme().danger,
            cx.theme().danger.opacity(0.12),
            false,
        ),
    };
    let label: SharedString = resource_edit_status_compact_label(status, draft_persistence).into();
    let status_label = resource_edit_status_label(status, draft_persistence);
    let accessible_label: SharedString = draft_error.filter(|_| draft_failed).map_or_else(
        || status_label.into(),
        |error| format!("{status_label}: {error}").into(),
    );
    let tooltip_label = accessible_label.clone();

    Some(
        div()
            .id("resource-edit-status")
            .debug_selector(|| "resource-edit-status".to_owned())
            .role(Role::Status)
            .child(announce("resource-edit-status", accessible_label.clone()))
            .aria_label(accessible_label)
            .flex()
            .items_center()
            .justify_center()
            .gap_1()
            .flex_shrink_0()
            .h_6()
            .min_w(px(80.))
            .px_2()
            .rounded(px(6.))
            .text_xs()
            .font_medium()
            .bg(background)
            .text_color(foreground)
            .tooltip(move |window, cx| Tooltip::new(tooltip_label.clone()).build(window, cx))
            .when(is_saving, |this| {
                this.child(
                    Spinner::new()
                        .icon(icon.clone())
                        .with_size(px(14.))
                        .color(foreground),
                )
            })
            .when(!is_saving, |this| this.child(Icon::new(icon).size_3p5()))
            .child(label)
            .into_any_element(),
    )
}

#[cfg(test)]
pub(crate) mod tests;
